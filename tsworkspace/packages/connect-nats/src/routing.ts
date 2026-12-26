import {
  ContentType,
  method,
  service,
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

export function methodOptions(descriptor: DescMethod) {
  return getOption(descriptor, method);
}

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
    new TextEncoder().encode(subject).length > maxBytes ||
    tokens.length < minTokens ||
    tokens.length > maxTokens
  ) {
    invalid('Invalid NATS subject or subject exceeds configured limits');
  }
}

/** Resolve exactly one publish subject. An explicit method subject replaces the entire derived route. */
export function resolveSubject(rpc: DescMethod, options: RoutingOptions = {}): string {
  const { endpointSubjects } = methodOptions(rpc);
  const { subjectLayouts } = serviceOptions(rpc.parent);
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
  return subject;
}

/** Preflight all routes together to catch collisions across service boundaries. */
export function validateRoutes(services: readonly DescService[], options: RoutingOptions = {}): void {
  validateMethods(
    services.flatMap((service) => service.methods),
    options,
  );
}

export function validateMethods(methods: readonly DescMethod[], options: RoutingOptions): void {
  const routes = new Map<string, DescMethod>();
  for (const rpc of methods) {
    const subject = resolveSubject(rpc, options);
    const existing = routes.get(subject);
    if (existing && existing !== rpc) invalid(`NATS subject collision on ${subject}`);
    routes.set(subject, rpc);
  }
}

export function selectEncoding(descriptor: DescService, requested?: string): Encoding {
  const { contentType } = serviceOptions(descriptor);
  const encoding = requested ?? (contentType === ContentType.JSON ? 'application/json' : 'application/protobuf');
  if (
    (encoding === 'application/json' && contentType === ContentType.JSON) ||
    (encoding === 'application/protobuf' && contentType === ContentType.PROTOBUF) ||
    (contentType === ContentType.UNSPECIFIED &&
      (encoding === 'application/json' || encoding === 'application/protobuf'))
  ) {
    return encoding;
  }
  return invalid(`Unsupported NATS content type for ${descriptor.typeName}`);
}
