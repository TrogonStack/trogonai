import type { Tone } from '@/components/lifecycle-badge';

import {
  natsServerAddressSummary,
  type NatsAdministrationInventory,
  type NatsAdministrationResource,
  type NatsAdministrationResourceState,
  type NatsAdministrationUnavailableReason,
} from './domain/inventory';

export const natsResourceKindLabels = {
  server: 'Server',
  operator: 'Operator',
  account: 'Account',
  user: 'User',
  credential: 'Credential',
  stream: 'Stream',
  consumer: 'Consumer',
  key_value_bucket: 'KV bucket',
  object_store: 'Object Store',
  leaf_node: 'Leaf node',
} as const satisfies Record<NatsAdministrationResource['kind'], string>;

const unavailableReasonLabels: Record<NatsAdministrationUnavailableReason, string> = {
  connection: 'Connection unavailable',
  authorization: 'Authorization unavailable',
  timeout: 'Timed out',
  invalid_response: 'Invalid response',
};

export function natsResourceStateView(state: NatsAdministrationResourceState): { label: string; tone: Tone } {
  switch (state.kind) {
    case 'configured':
      return { label: 'Configured', tone: 'info' };
    case 'observed':
      return { label: 'Observed', tone: 'success' };
    case 'validated':
      return { label: 'Validated', tone: 'success' };
    case 'stale':
      return { label: 'Stale', tone: 'warning' };
    case 'unavailable':
      return { label: unavailableReasonLabels[state.reason], tone: 'danger' };
    case 'redacted':
      return { label: 'Redacted', tone: 'neutral' };
  }
}

export function natsResourceEvidence(state: NatsAdministrationResourceState): string {
  switch (state.kind) {
    case 'configured':
      return `Configured ${instant(state.configuredAt)}`;
    case 'observed':
      return state.observedAt ? `Observed ${instant(state.observedAt)}` : 'Observation time not reported';
    case 'validated':
      return state.validatedAt
        ? `Validated ${instant(state.validatedAt)}`
        : 'Validation time not reported';
    case 'stale':
      return state.staleSince ? `Stale since ${instant(state.staleSince)}` : 'Stale since unknown';
    case 'unavailable':
      return state.lastObservedAt ? `Last observed ${instant(state.lastObservedAt)}` : 'No observation retained';
    case 'redacted':
      return state.observedAt ? `Observed ${instant(state.observedAt)}` : 'Redacted observation';
  }
}

export function natsResourceScope(resource: NatsAdministrationResource): string {
  switch (resource.kind) {
    case 'server':
      return natsServerAddressSummary(resource.address);
    case 'operator':
      return 'Operator';
    case 'account':
      return resource.operatorId ? `Operator ${resource.operatorId}` : 'Operator unknown';
    case 'user':
      return `Account ${resource.accountId}`;
    case 'credential':
      return credentialModeLabel(resource.mode);
    case 'stream':
    case 'key_value_bucket':
    case 'object_store':
      return `Environment ${resource.environmentId}`;
    case 'consumer':
      return `Stream ${resource.streamId}`;
    case 'leaf_node':
      return `${resource.cluster || 'No cluster'} · ${resource.domain || 'No domain'}`;
  }
}

export function natsResourceDetails(resource: NatsAdministrationResource): string {
  switch (resource.kind) {
    case 'server':
      return resource.address.userInfo === 'redacted' ? 'User info redacted' : 'No user info in address';
    case 'operator':
      return `Issuer ${resource.issuer || 'not reported'}`;
    case 'account':
      return `${count(resource.clientConnections)} clients · ${count(resource.subscriptions)} subscriptions`;
    case 'user':
      return 'Public identity metadata';
    case 'credential':
      return 'Secret material withheld';
    case 'stream':
      return `${count(resource.messages)} messages · ${bytes(resource.bytes)} · ${resource.replicas} replicas`;
    case 'consumer':
      return `${count(resource.ackPending)} ack pending · ${count(resource.waiting)} waiting`;
    case 'key_value_bucket':
      return `${count(resource.messages)} messages · history ${resource.history}`;
    case 'object_store':
      return `${count(resource.messages)} messages · ${bytes(resource.bytes)}`;
    case 'leaf_node':
      return `${count(resource.subscriptions)} subscriptions`;
  }
}

export type NatsInventorySection = 'all' | 'environment' | 'identity' | 'jetstream' | 'storage' | 'leaf';

export function natsInventorySection(resource: NatsAdministrationResource): Exclude<NatsInventorySection, 'all'> {
  switch (resource.kind) {
    case 'server':
      return 'environment';
    case 'operator':
    case 'account':
    case 'user':
    case 'credential':
      return 'identity';
    case 'stream':
    case 'consumer':
      return 'jetstream';
    case 'key_value_bucket':
    case 'object_store':
      return 'storage';
    case 'leaf_node':
      return 'leaf';
  }
}

export function summarizeNatsInventory(inventory: NatsAdministrationInventory) {
  const resources = inventory.resources;
  return {
    identity: resources.filter((resource) => natsInventorySection(resource) === 'identity').length,
    jetstream: resources.filter((resource) => natsInventorySection(resource) === 'jetstream').length,
    storage: resources.filter((resource) => natsInventorySection(resource) === 'storage').length,
    leaf: resources.filter((resource) => natsInventorySection(resource) === 'leaf').length,
    attention: resources.filter((resource) => resource.state.kind === 'stale' || resource.state.kind === 'unavailable')
      .length,
  };
}

function credentialModeLabel(mode: 'none' | 'credentials_file' | 'jwt_and_seed' | 'nkey' | 'token'): string {
  const labels = {
    none: 'No credential mode',
    credentials_file: 'Credentials file',
    jwt_and_seed: 'JWT and seed',
    nkey: 'NKey',
    token: 'Token',
  } as const;
  return labels[mode];
}

function instant(value: Date): string {
  return `${value.toISOString().slice(0, 19)}Z`;
}

function count(value: number): string {
  return new Intl.NumberFormat('en').format(value);
}

function bytes(value: number): string {
  if (value < 1024) return `${count(value)} B`;
  const units = ['KiB', 'MiB', 'GiB', 'TiB'] as const;
  let size = value / 1024;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return `${new Intl.NumberFormat('en', { maximumFractionDigits: 1 }).format(size)} ${units[unit]}`;
}
