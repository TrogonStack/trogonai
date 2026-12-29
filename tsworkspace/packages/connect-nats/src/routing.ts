import {
  ContentType,
  method,
  service,
  type ServiceOptions,
  SubjectLayout,
} from '@buf/trogonstack_trogon-proto.bufbuild_es/trogon/nats/micro/v1alpha1/options_pb.js';
import { type DescMethod, type DescService, getOption } from '@bufbuild/protobuf';
import { Code, ConnectError } from '@connectrpc/connect';

import { streamControlParent } from './protocol.js';
import type { Encoding } from './wire.js';

export interface RoutingOptions {
  /** Overrides the protobuf package for prefix-service-method routes. Required if the service has no package. */
  subjectPrefix?: string;
  /** Used when no explicit layout or subject is present. */
  defaultLayout?: 'prefix-service-method' | 'package-method';
  /** Local policy, independent of the broker's control line and payload limits. */
  subjectLimits?: { minTokens?: number; maxTokens?: number; maxBytes?: number };
}

export interface ClientRoutingOptions extends RoutingOptions {
  /** Choose a declared publish subject when preparing a method. Required for multiple distinct routes. */
  selectSubject?: (method: DescMethod, subjects: readonly string[]) => string | undefined;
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

/** Every subject a responder registers for this method. */
export function resolveSubjects(rpc: DescMethod, options: RoutingOptions = {}): readonly string[] {
  return prepareEndpoint(rpc, serviceOptions(rpc.parent), options).subjects;
}

/** Resolve one publish subject without relying on descriptor ordering. */
export function resolveSubject(rpc: DescMethod, options: ClientRoutingOptions = {}): string {
  return publishSubject(rpc, resolveSubjects(rpc, options), options);
}

function publishSubject(rpc: DescMethod, subjects: readonly string[], { selectSubject }: ClientRoutingOptions) {
  const selected = selectSubject?.(rpc, subjects);
  if (selected === undefined) {
    if (subjects.length === 1) return subjects[0];
    invalid(`Select a NATS subject for ${rpc.parent.typeName}.${rpc.name}`);
  }
  if (!subjects.includes(selected)) invalid(`Undeclared NATS subject for ${rpc.parent.typeName}.${rpc.name}`);
  return selected;
}

function convention(layout: SubjectLayout, options: RoutingOptions) {
  switch (layout) {
    case SubjectLayout.UNSPECIFIED:
      return options.defaultLayout ?? 'prefix-service-method';
    case SubjectLayout.PREFIX_SERVICE_METHOD:
      return 'prefix-service-method';
    case SubjectLayout.PACKAGE_METHOD:
      return 'package-method';
    default:
      invalid('Unknown NATS subject layout');
  }
}

// Rust orders discovery names by UTF-8 bytes, equivalent to Unicode code point order.
function compareSubjects(a: string, b: string) {
  for (let i = 0; i < Math.min(a.length, b.length); i++) {
    const difference = a.codePointAt(i)! - b.codePointAt(i)!;
    if (difference) return difference;
  }
  return a.length - b.length;
}

function usesStreamControls(rpc?: DescMethod) {
  return rpc?.methodKind === 'client_streaming' || rpc?.methodKind === 'bidi_streaming';
}

export function prepareEndpoint(rpc: DescMethod, { subjectLayouts }: ServiceOptions, options: RoutingOptions) {
  const { endpointSubjects, metadata } = getOption(rpc, method);
  const subjects = new Set(endpointSubjects);
  for (const layout of subjectLayouts.length ? subjectLayouts : [SubjectLayout.UNSPECIFIED]) {
    const format = convention(layout, options);
    if (endpointSubjects.length) continue;
    if (format === 'package-method') {
      if (!rpc.parent.file.proto.package) invalid('Package-method routing requires a protobuf package');
      subjects.add(`${rpc.parent.file.proto.package}.${rpc.name}`);
    } else if (format === 'prefix-service-method') {
      const prefix = options.subjectPrefix ?? rpc.parent.file.proto.package;
      if (!prefix) invalid('Prefix-service-method routing requires a protobuf package or a nonempty subjectPrefix');
      subjects.add(`${prefix}.${rpc.parent.name}.${rpc.name}`);
    } else {
      invalid('Unknown default subject layout');
    }
  }
  for (const subject of subjects) {
    validateSubject(subject, options.subjectLimits);
    const parent = streamControlParent(subject);
    if (parent && subjects.has(parent) && usesStreamControls(rpc)) {
      invalid(`NATS stream control collision on ${subject}`);
    }
  }
  return { subjects: Object.freeze([...subjects].sort(compareSubjects)), metadata };
}

export class RouteClaims {
  readonly methods = new Map<string, DescMethod>();
  // Remember literal endpoints under ._rpc.* in case their parent is registered later.
  readonly #controlParents = new Set<string>();

  constructor(existing?: ReadonlyMap<string, DescMethod>) {
    if (existing) {
      for (const [subject, rpc] of existing) this.#add(subject, rpc);
    }
  }

  #add(subject: string, rpc: DescMethod) {
    this.methods.set(subject, rpc);
    const parent = streamControlParent(subject);
    if (parent) this.#controlParents.add(parent);
  }

  claim(subjects: readonly string[], rpc: DescMethod) {
    for (const subject of subjects) {
      const existing = this.methods.get(subject);
      if (existing && existing !== rpc) invalid(`NATS subject collision on ${subject}`);
      const parent = streamControlParent(subject);
      if (
        (parent && usesStreamControls(this.methods.get(parent))) ||
        (usesStreamControls(rpc) && this.#controlParents.has(subject))
      ) {
        invalid(`NATS stream control collision on ${subject}`);
      }
    }
    for (const subject of subjects) this.#add(subject, rpc);
  }
}

/** Preflight all routes together to catch collisions across service boundaries. */
export function validateRoutes(services: readonly DescService[], options: RoutingOptions = {}): void {
  const routes = new RouteClaims();
  for (const descriptor of services) {
    const discovery = serviceOptions(descriptor);
    for (const rpc of descriptor.methods) {
      routes.claim(prepareEndpoint(rpc, discovery, options).subjects, rpc);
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
  options: ClientRoutingOptions,
  requested: Encoding | undefined,
  routes: RouteClaims,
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
    const { subjects } = prepareEndpoint(rpc, binding.discovery, options);
    const subject = publishSubject(rpc, subjects, options);
    routes.claim(subjects, rpc);
    const prepared = { subject, encoding: binding.encoding, url: `nats:///${subject}` };
    methods.set(rpc, prepared);
    return prepared;
  };
}
