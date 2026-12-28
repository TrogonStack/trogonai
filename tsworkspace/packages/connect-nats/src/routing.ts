import {
  ContentType,
  method,
  service,
  type ServiceOptions,
  SubjectLayout,
} from '@buf/trogonstack_trogon-proto.bufbuild_es/trogon/nats/micro/v1alpha1/options_pb.js';
import { type DescMethod, type DescService, getOption } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';

import type { Encoding } from './wire.js';

export interface RoutingOptions {
  /** Overrides the protobuf package for prefix-service-method routes. Required if the service has no package. */
  subjectPrefix?: string;
  /** Used when no explicit layout or subject is present. */
  defaultLayout?: 'prefix-service-method' | 'package-method';
  /** Local policy, independent of the broker's control line and payload limits. */
  subjectLimits?: { minTokens?: number; maxTokens?: number; maxBytes?: number };
}

export function serviceOptions(descriptor: DescService) {
  return getOption(descriptor, service);
}

const utf8 = new TextEncoder();

function invalid(reason: string): never {
  throw new ConnectError(reason, Code.InvalidArgument);
}

export function validateSubject(
  subject: string,
  { minTokens = 2, maxTokens = 16, maxBytes = 256 }: RoutingOptions['subjectLimits'] = {},
) {
  if (![minTokens, maxTokens, maxBytes].every((n) => Number.isSafeInteger(n) && n > 0) || minTokens > maxTokens) {
    invalid('Invalid subject limits');
  }
  const tokens = subject.split('.');
  if (
    tokens.some((t) => !t || /[\s*>\p{Cc}]/u.test(t)) ||
    utf8.encode(subject).length > maxBytes ||
    tokens.length < minTokens ||
    tokens.length > maxTokens
  ) {
    invalid('Invalid NATS subject or subject exceeds configured limits');
  }
}

/** Resolve exactly one publish subject. An explicit method subject replaces the entire derived route. */
export function resolveSubject(rpc: DescMethod, options: RoutingOptions = {}): string {
  return prepareEndpoint(rpc, serviceOptions(rpc.parent), options).subject;
}

export function prepareEndpoint(rpc: DescMethod, { subjectLayouts }: ServiceOptions, options: RoutingOptions) {
  const { endpointSubjects, metadata } = getOption(rpc, method);
  if (endpointSubjects.length > 1 || subjectLayouts.length > 1) invalid('Ambiguous NATS routing options');
  const [layout = SubjectLayout.UNSPECIFIED] = subjectLayouts;
  let convention;
  switch (layout) {
    case SubjectLayout.UNSPECIFIED:
      convention = options.defaultLayout ?? 'prefix-service-method';
      break;
    case SubjectLayout.PREFIX_SERVICE_METHOD:
      convention = 'prefix-service-method';
      break;
    case SubjectLayout.PACKAGE_METHOD:
      convention = 'package-method';
      break;
    default:
      invalid('Unknown NATS subject layout');
  }

  let [subject] = endpointSubjects;
  if (!endpointSubjects.length) {
    if (convention === 'package-method') {
      if (!rpc.parent.file.proto.package) invalid('Package-method routing requires a protobuf package');
      subject = `${rpc.parent.file.proto.package}.${rpc.name}`;
    } else if (convention === 'prefix-service-method') {
      const prefix = options.subjectPrefix ?? rpc.parent.file.proto.package;
      if (!prefix) invalid('Prefix-service-method routing requires a protobuf package or a nonempty subjectPrefix');
      subject = `${prefix}.${rpc.parent.name}.${rpc.name}`;
    } else {
      invalid('Unknown default subject layout');
    }
  }
  validateSubject(subject, options.subjectLimits);
  return { subject, metadata };
}

export function claimSubject(routes: Map<string, DescMethod>, subject: string, rpc: DescMethod) {
  const existing = routes.get(subject);
  if (existing && existing !== rpc) invalid(`NATS subject collision on ${subject}`);
  routes.set(subject, rpc);
}

/** Preflight all routes together to catch collisions across service boundaries. */
export function validateRoutes(services: readonly DescService[], options: RoutingOptions = {}): void {
  const routes = new Map<string, DescMethod>();
  for (const descriptor of services) {
    const discovery = serviceOptions(descriptor);
    for (const rpc of descriptor.methods) {
      claimSubject(routes, prepareEndpoint(rpc, discovery, options).subject, rpc);
    }
  }
}

export function selectEncoding(descriptor: DescService, requested?: string): Encoding {
  return prepareEncoding(descriptor, serviceOptions(descriptor)).select(requested);
}

/** Resolve the service restriction once. The request's actual content type can still vary. */
export function prepareEncoding(descriptor: DescService, { contentType }: ServiceOptions) {
  const unsupported = () => invalid(`Unsupported NATS content type for ${descriptor.typeName}`);
  let required: Encoding | undefined;
  switch (contentType) {
    case ContentType.JSON:
      required = 'application/json';
      break;
    case ContentType.PROTOBUF:
      required = 'application/protobuf';
      break;
    case ContentType.UNSPECIFIED:
      break;
    default:
      unsupported();
  }
  const defaultEncoding: Encoding = required ?? 'application/protobuf';
  return {
    defaultEncoding,
    select(requested: string = defaultEncoding): Encoding {
      if (required && requested !== required) return unsupported();
      if (requested === 'application/json' || requested === 'application/protobuf') return requested;
      return unsupported();
    },
  };
}

export interface PreparedMethod {
  readonly subject: string;
  readonly url: string;
  readonly encoding: Encoding;
}

/** Each transport owns its routes. Two transports may bind a descriptor differently. */
export function createMethodResolver(
  options: RoutingOptions,
  requested: Encoding | undefined,
  subjects: Map<string, DescMethod>,
) {
  const methods = new Map<DescMethod, PreparedMethod>();
  const services = new WeakMap<DescService, { discovery: ServiceOptions; encoding: Encoding }>();
  return (rpc: DescMethod): PreparedMethod => {
    const cached = methods.get(rpc);
    if (cached) return cached;

    let binding = services.get(rpc.parent);
    if (!binding) {
      const discovery = serviceOptions(rpc.parent);
      const encoding = prepareEncoding(rpc.parent, discovery).select(requested);
      binding = { discovery, encoding };
      services.set(rpc.parent, binding);
    }
    const { subject } = prepareEndpoint(rpc, binding.discovery, options);
    claimSubject(subjects, subject, rpc);
    const prepared = { subject, encoding: binding.encoding, url: `nats:///${subject}` };
    methods.set(rpc, prepared);
    return prepared;
  };
}
