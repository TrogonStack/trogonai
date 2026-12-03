import { clone, create, fromBinary, toBinary, type DescEnum } from '@bufbuild/protobuf';
import {
  isReflectList,
  isReflectMap,
  isReflectMessage,
  reflect,
  type ReflectMessage,
} from '@bufbuild/protobuf/reflect';

import { DigestSchema } from './gen/trogonai/agents/agents/v1alpha1/digest_pb';
import {
  ProviderConfigurationArtifactSchema,
  ProviderConfigurationFeatureIdSchema,
  ProviderConfigurationSpecificationSchema,
  type ProviderConfigurationArtifact,
  type ProviderConfigurationSpecification,
} from './gen/trogonai/model_access/provider_management/v1alpha1/configuration_pb';

export const providerConfigurationVersion = '1';
export const providerConfigurationBaselineFeature = 'provider_management.specification.v1';
export const providerConfigurationManagedOAuth2Feature = 'provider_management.authentication.managed_oauth2.v1';

export enum ProviderConfigurationArtifactFailure {
  InvalidEnvelope = 'invalid-envelope',
  UnsupportedVersion = 'unsupported-version',
  UnsupportedFeature = 'unsupported-feature',
  DigestMismatch = 'digest-mismatch',
  MalformedPayload = 'malformed-payload',
  VersionMismatch = 'version-mismatch',
  RequiredFeaturesMismatch = 'required-features-mismatch',
  UnknownField = 'unknown-field',
  UnknownEnum = 'unknown-enum',
}

export class ProviderConfigurationArtifactError extends Error {
  readonly name = 'ProviderConfigurationArtifactError';

  constructor(
    readonly failure: ProviderConfigurationArtifactFailure,
    readonly fieldPath?: string,
  ) {
    super(`Provider configuration artifact rejected: ${failure}.`);
  }
}

export type ConfigurationSha256 = (bytes: Uint8Array) => Promise<Uint8Array>;

export interface ProviderConfigurationReader {
  readonly supportedFeatures: ReadonlySet<string>;
  readonly sha256: ConfigurationSha256;
}

function reject(failure: ProviderConfigurationArtifactFailure, fieldPath?: string): never {
  throw new ProviderConfigurationArtifactError(failure, fieldPath);
}

function requireKnownEnum(descriptor: DescEnum, value: unknown, fieldPath: string) {
  if (!descriptor.values.some((item) => item.number === value)) {
    reject(ProviderConfigurationArtifactFailure.UnknownEnum, fieldPath);
  }
}

function requireKnownFields(message: ReflectMessage, path: string) {
  if (message.getUnknown()?.length) reject(ProviderConfigurationArtifactFailure.UnknownField, path);

  for (const field of message.fields) {
    if (!message.isSet(field)) continue;
    const fieldPath = `${path}.${field.name}`;
    const value = message.get(field);
    if (field.fieldKind === 'enum') requireKnownEnum(field.enum, value, fieldPath);
    if (isReflectMessage(value)) requireKnownFields(value, fieldPath);
    if (isReflectList(value)) {
      for (const entry of value) {
        if (isReflectMessage(entry)) requireKnownFields(entry, fieldPath);
        if (field.fieldKind === 'list' && field.listKind === 'enum') {
          requireKnownEnum(field.enum, entry, fieldPath);
        }
      }
    }
    if (isReflectMap(value)) {
      for (const entry of value.values()) {
        if (isReflectMessage(entry)) requireKnownFields(entry, fieldPath);
        if (field.fieldKind === 'map' && field.mapKind === 'enum') {
          requireKnownEnum(field.enum, entry, fieldPath);
        }
      }
    }
  }
}

function requireFeatures(features: readonly string[], supported?: ReadonlySet<string>) {
  if (
    features.some((feature) => typeof feature !== 'string' || !feature) ||
    new Set(features).size !== features.length ||
    !features.includes(providerConfigurationBaselineFeature)
  ) {
    reject(ProviderConfigurationArtifactFailure.InvalidEnvelope, 'required_features');
  }
  if (supported && features.some((feature) => !supported.has(feature))) {
    reject(ProviderConfigurationArtifactFailure.UnsupportedFeature, 'required_features');
  }
}

function authenticationFeatureRequirement(specification: ProviderConfigurationSpecification) {
  if (specification.authentication?.method.case === 'managedOauth2') {
    return {
      feature: providerConfigurationManagedOAuth2Feature,
      fieldPath: 'specification.authentication.managed_oauth2',
    };
  }
  return undefined;
}

function requireAuthenticationFeature(specification: ProviderConfigurationSpecification, features: readonly string[]) {
  const required = authenticationFeatureRequirement(specification);
  if (required && !features.includes(required.feature)) {
    reject(ProviderConfigurationArtifactFailure.RequiredFeaturesMismatch, required.fieldPath);
  }
}

export async function createProviderConfigurationArtifact(
  specification: ProviderConfigurationSpecification,
  sha256: ConfigurationSha256,
  requiredFeatures?: readonly string[],
): Promise<ProviderConfigurationArtifact> {
  if (specification.contractVersion !== providerConfigurationVersion) {
    reject(ProviderConfigurationArtifactFailure.UnsupportedVersion, 'contract_version');
  }
  const declared = specification.requiredFeatures.map((feature) => feature.value);
  const features = [...(requiredFeatures ?? (declared.length ? declared : [providerConfigurationBaselineFeature]))];
  const authenticationFeature = authenticationFeatureRequirement(specification);
  if (requiredFeatures === undefined && authenticationFeature && !features.includes(authenticationFeature.feature)) {
    features.push(authenticationFeature.feature);
  }
  requireFeatures(features);
  requireAuthenticationFeature(specification, features);
  if (declared.some((feature) => !features.includes(feature))) {
    reject(ProviderConfigurationArtifactFailure.RequiredFeaturesMismatch, 'required_features');
  }
  const committed = clone(ProviderConfigurationSpecificationSchema, specification);
  requireKnownFields(reflect(ProviderConfigurationSpecificationSchema, committed), 'specification');
  committed.requiredFeatures = features.map((value) => create(ProviderConfigurationFeatureIdSchema, { value }));
  const bytes = toBinary(ProviderConfigurationSpecificationSchema, committed);
  const digest = await sha256(bytes.slice());
  if (digest.length !== 32) reject(ProviderConfigurationArtifactFailure.InvalidEnvelope, 'configuration_digest');
  return create(ProviderConfigurationArtifactSchema, {
    specificationVersion: providerConfigurationVersion,
    configurationBytes: bytes,
    configurationDigest: create(DigestSchema, { algorithm: 'sha256', value: digest.slice() }),
    requiredFeatures: features.map((value) => create(ProviderConfigurationFeatureIdSchema, { value })),
  });
}

// This checks safe interpretation, not admission, driver support or all schema constraints.
export async function decodeProviderConfigurationArtifact(
  artifact: ProviderConfigurationArtifact,
  reader: ProviderConfigurationReader,
): Promise<ProviderConfigurationSpecification> {
  const retained = clone(ProviderConfigurationArtifactSchema, artifact);

  if (retained.specificationVersion !== providerConfigurationVersion) {
    reject(ProviderConfigurationArtifactFailure.UnsupportedVersion, 'specification_version');
  }
  requireKnownFields(reflect(ProviderConfigurationArtifactSchema, retained), 'artifact');
  requireFeatures(
    retained.requiredFeatures.map((feature) => feature.value),
    reader.supportedFeatures,
  );
  const digest = retained.configurationDigest;
  if (!digest || digest.algorithm !== 'sha256' || digest.value.length !== 32 || !retained.configurationBytes.length) {
    reject(ProviderConfigurationArtifactFailure.InvalidEnvelope);
  }
  const actual = await reader.sha256(retained.configurationBytes.slice());
  if (actual.length !== 32 || !actual.every((value, index) => value === digest.value[index])) {
    reject(ProviderConfigurationArtifactFailure.DigestMismatch, 'configuration_digest');
  }

  let specification: ProviderConfigurationSpecification;
  try {
    specification = fromBinary(ProviderConfigurationSpecificationSchema, retained.configurationBytes);
  } catch {
    reject(ProviderConfigurationArtifactFailure.MalformedPayload, 'configuration_bytes');
  }
  if (specification.contractVersion !== retained.specificationVersion) {
    reject(ProviderConfigurationArtifactFailure.VersionMismatch, 'contract_version');
  }
  requireKnownFields(reflect(ProviderConfigurationSpecificationSchema, specification), 'specification');
  const committedFeatures = specification.requiredFeatures.map((feature) => feature.value);
  requireFeatures(committedFeatures);
  if (
    !sameFeatures(
      committedFeatures,
      retained.requiredFeatures.map((feature) => feature.value),
    )
  ) {
    reject(ProviderConfigurationArtifactFailure.RequiredFeaturesMismatch, 'required_features');
  }
  requireAuthenticationFeature(specification, committedFeatures);
  return specification;
}

function sameFeatures(left: readonly string[], right: readonly string[]) {
  return left.length === right.length && left.every((value, index) => value === right[index]);
}
