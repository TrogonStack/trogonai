import { createHash } from 'node:crypto';

import { clone, create, fromBinary, toBinary } from '@bufbuild/protobuf';
import { BinaryWriter, WireType } from '@bufbuild/protobuf/wire';
import {
  DigestSchema,
  OpenAiOutputLimitField,
  ProviderApiFormat,
  ProviderAuthenticationSpecificationSchema,
  ProviderConfigurationArtifactFailure,
  ProviderConfigurationArtifactSchema,
  ProviderConfigurationFeatureIdSchema,
  ProviderConfigurationSpecificationSchema,
  ProviderDiscoveryMode,
  ProviderEndpointPathConvention,
  createProviderConfigurationArtifact,
  decodeProviderConfigurationArtifact,
  providerConfigurationBaselineFeature,
  providerConfigurationManagedOAuth2Feature,
  type ProviderConfigurationArtifact,
} from '@trogonai/proto';
import { describe, expect, it, vi } from 'vitest';

const sha256 = async (bytes: Uint8Array) => new Uint8Array(createHash('sha256').update(bytes).digest());
const reader = { supportedFeatures: new Set([providerConfigurationBaselineFeature]), sha256 };
const managedOAuth2Feature = providerConfigurationManagedOAuth2Feature;

function specification() {
  return create(ProviderConfigurationSpecificationSchema, {
    contractVersion: '1',
    requiredFeatures: [{ value: providerConfigurationBaselineFeature }],
    provider: { value: 'custom' },
    endpoint: {
      endpoint: {
        case: 'network',
        value: {
          baseUrl: 'https://api.example.invalid/prefix/',
          pathConvention: ProviderEndpointPathConvention.APPEND_PROTOCOL_PATH,
        },
      },
    },
    modelSelection: {
      listedModels: { models: [{ value: 'namespace/Model:Alias' }] },
      discovery: { mode: ProviderDiscoveryMode.SELECTED, rules: [] },
    },
    compatibility: {
      defaultFormats: { formats: [ProviderApiFormat.OPENAI_CHAT_COMPLETIONS, ProviderApiFormat.SYSTEM_ONE] },
      modelOverrides: [
        { match: { pattern: 'namespace/Model:*' }, replacementFormats: { formats: [] } },
        { match: { pattern: '*' }, replacementFormats: { formats: [ProviderApiFormat.OPENAI_DECISIONS] } },
      ],
      outputLimit: OpenAiOutputLimitField.INFER_FROM_MODEL,
    },
  });
}

async function envelope(bytes: Uint8Array, version = '1'): Promise<ProviderConfigurationArtifact> {
  return create(ProviderConfigurationArtifactSchema, {
    specificationVersion: version,
    configurationBytes: bytes,
    configurationDigest: create(DigestSchema, { algorithm: 'sha256', value: await sha256(bytes) }),
    requiredFeatures: [{ value: providerConfigurationBaselineFeature }],
  });
}

function managedOAuth2Specification() {
  const source = specification();
  source.authentication = create(ProviderAuthenticationSpecificationSchema, {
    method: {
      case: 'managedOauth2',
      value: { presentation: { presentation: { case: 'bearerToken', value: {} } } },
    },
  });
  return source;
}

describe('managed OAuth2 feature negotiation', () => {
  it('commits the managed OAuth2 feature automatically for a selected draft', async () => {
    const source = managedOAuth2Specification();
    const artifact = await createProviderConfigurationArtifact(source, sha256);
    const expected = [providerConfigurationBaselineFeature, 'provider_management.authentication.managed_oauth2.v1'];

    expect(artifact.requiredFeatures.map((feature) => feature.value)).toEqual(expected);
    const committed = fromBinary(ProviderConfigurationSpecificationSchema, artifact.configurationBytes);
    expect(committed.requiredFeatures.map((feature) => feature.value)).toEqual(expected);
    expect(committed.authentication).toEqual(source.authentication);
    expect(source.requiredFeatures.map((feature) => feature.value)).toEqual([providerConfigurationBaselineFeature]);
  });

  it('rejects an explicitly supplied feature set that omits managed OAuth2 before hashing', async () => {
    const hash = vi.fn(sha256);
    await expect(
      createProviderConfigurationArtifact(managedOAuth2Specification(), hash, [providerConfigurationBaselineFeature]),
    ).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.RequiredFeaturesMismatch,
      fieldPath: 'specification.authentication.managed_oauth2',
    });
    expect(hash).not.toHaveBeenCalled();
  });

  it('rejects managed OAuth2 payloads missing their semantic feature even with matching envelope metadata', async () => {
    const artifact = await envelope(toBinary(ProviderConfigurationSpecificationSchema, managedOAuth2Specification()));
    await expect(
      decodeProviderConfigurationArtifact(artifact, {
        ...reader,
        supportedFeatures: new Set([providerConfigurationBaselineFeature, managedOAuth2Feature]),
      }),
    ).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.RequiredFeaturesMismatch,
      fieldPath: 'specification.authentication.managed_oauth2',
    });
  });

  it('rejects a correctly declared managed OAuth2 artifact for a baseline-only reader before hashing', async () => {
    const artifact = await createProviderConfigurationArtifact(managedOAuth2Specification(), sha256);
    const verify = vi.fn(sha256);
    await expect(decodeProviderConfigurationArtifact(artifact, { ...reader, sha256: verify })).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.UnsupportedFeature,
    });
    expect(verify).not.toHaveBeenCalled();
  });

  it('preserves explicitly declared feature order for a reader that opts in', async () => {
    const source = managedOAuth2Specification();
    source.requiredFeatures = [managedOAuth2Feature, providerConfigurationBaselineFeature].map((value) =>
      create(ProviderConfigurationFeatureIdSchema, { value }),
    );
    const expectedBytes = toBinary(ProviderConfigurationSpecificationSchema, source);
    const artifact = await createProviderConfigurationArtifact(source, sha256);
    const decoded = await decodeProviderConfigurationArtifact(artifact, {
      ...reader,
      supportedFeatures: new Set([providerConfigurationBaselineFeature, managedOAuth2Feature]),
    });

    expect(artifact.configurationBytes).toEqual(expectedBytes);
    expect(decoded).toEqual(source);
    expect(artifact.requiredFeatures.map((feature) => feature.value)).toEqual([
      managedOAuth2Feature,
      providerConfigurationBaselineFeature,
    ]);
  });

  it('preserves legacy subscription bytes and baseline-only interpretation', async () => {
    const source = create(ProviderConfigurationSpecificationSchema, {
      contractVersion: '1',
      requiredFeatures: [{ value: providerConfigurationBaselineFeature }],
      authentication: { method: { case: 'subscription', value: {} } },
    });
    const expectedBytes = Uint8Array.from(
      Buffer.from(
        '0a013132020a0062260a2470726f76696465725f6d616e6167656d656e742e73706563696669636174696f6e2e7631',
        'hex',
      ),
    );
    const artifact = await createProviderConfigurationArtifact(source, sha256);

    expect(artifact.configurationBytes).toEqual(expectedBytes);
    expect(artifact.configurationDigest!.value).toEqual(await sha256(expectedBytes));
    expect(artifact.requiredFeatures.map((feature) => feature.value)).toEqual([providerConfigurationBaselineFeature]);
    expect(await decodeProviderConfigurationArtifact(artifact, reader)).toEqual(source);
  });
});

describe('provider management artifact compatibility', () => {
  it('retains independent model selection, empty replacements, order and exact endpoint spelling', async () => {
    const source = specification();
    const artifact = await createProviderConfigurationArtifact(source, sha256);
    const decoded = await decodeProviderConfigurationArtifact(artifact, reader);

    expect(decoded).toEqual(source);
    expect(decoded.modelSelection?.listedModels?.models[0]?.value).toBe('namespace/Model:Alias');
    expect(decoded.modelSelection?.discovery?.mode).toBe(ProviderDiscoveryMode.SELECTED);
    expect(decoded.compatibility?.modelOverrides[0]?.replacementFormats).toBeDefined();
    expect(decoded.compatibility?.modelOverrides[0]?.replacementFormats?.formats).toEqual([]);
    expect(decoded.compatibility?.modelOverrides[1]?.replacementFormats?.formats).toEqual([
      ProviderApiFormat.OPENAI_DECISIONS,
    ]);
  });

  it('distinguishes an omitted list from an explicitly empty list', async () => {
    const absent = create(ProviderConfigurationSpecificationSchema, { contractVersion: '1', modelSelection: {} });
    const empty = create(ProviderConfigurationSpecificationSchema, {
      contractVersion: '1',
      modelSelection: { listedModels: { models: [] } },
    });
    const readAbsent = await decodeProviderConfigurationArtifact(
      await createProviderConfigurationArtifact(absent, sha256),
      reader,
    );
    const readEmpty = await decodeProviderConfigurationArtifact(
      await createProviderConfigurationArtifact(empty, sha256),
      reader,
    );

    expect(readAbsent.modelSelection?.listedModels).toBeUndefined();
    expect(readEmpty.modelSelection?.listedModels).toBeDefined();
    expect(readEmpty.modelSelection?.listedModels?.models).toEqual([]);
  });

  it('relays a future payload with unknown fields exactly while rejecting its interpretation', async () => {
    const future = specification();
    future.contractVersion = '2';
    const known = toBinary(ProviderConfigurationSpecificationSchema, future);
    const extension = new BinaryWriter().tag(200, WireType.LengthDelimited).string('future-behavior').finish();
    const bytes = new Uint8Array([...known, ...extension]);
    const artifact = await envelope(bytes, '2');
    const relayed = fromBinary(
      ProviderConfigurationArtifactSchema,
      toBinary(ProviderConfigurationArtifactSchema, artifact),
    );
    const verify = vi.fn(sha256);

    expect(relayed.configurationBytes).toEqual(bytes);
    expect(relayed.configurationDigest).toEqual(artifact.configurationDigest);
    await expect(decodeProviderConfigurationArtifact(relayed, { ...reader, sha256: verify })).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.UnsupportedVersion,
    });
    expect(verify).not.toHaveBeenCalled();
  });

  it('rejects an unsupported required feature before decoding or hashing', async () => {
    const artifact = await createProviderConfigurationArtifact(specification(), sha256, [
      providerConfigurationBaselineFeature,
      'example.future-capability',
    ]);
    const verify = vi.fn(sha256);

    await expect(decodeProviderConfigurationArtifact(artifact, { ...reader, sha256: verify })).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.UnsupportedFeature,
    });
    expect(verify).not.toHaveBeenCalled();
  });

  it('detects a stripped feature requirement against the committed payload', async () => {
    const artifact = await createProviderConfigurationArtifact(specification(), sha256, [
      providerConfigurationBaselineFeature,
      'example.future-capability',
    ]);
    const bytes = artifact.configurationBytes.slice();
    const digest = artifact.configurationDigest!.value.slice();
    artifact.requiredFeatures = [
      create(ProviderConfigurationFeatureIdSchema, { value: providerConfigurationBaselineFeature }),
    ];

    await expect(decodeProviderConfigurationArtifact(artifact, reader)).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.RequiredFeaturesMismatch,
    });
    expect(artifact.configurationBytes).toEqual(bytes);
    expect(artifact.configurationDigest!.value).toEqual(digest);
  });

  it('cannot drop a feature declared by an authored specification', async () => {
    const source = specification();
    source.requiredFeatures.push(create(ProviderConfigurationFeatureIdSchema, { value: 'example.future-capability' }));

    await expect(
      createProviderConfigurationArtifact(source, sha256, [providerConfigurationBaselineFeature]),
    ).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.RequiredFeaturesMismatch,
    });
  });

  it('rejects unknown data on a feature declaration before rebuilding its envelope', async () => {
    const source = specification();
    source.requiredFeatures[0]!.$unknown = [{ no: 200, wireType: WireType.Varint, data: Uint8Array.of(1) }];

    await expect(createProviderConfigurationArtifact(source, sha256)).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.UnknownField,
    });
  });

  it('rejects unknown semantic fields even if the envelope claims the current version', async () => {
    const known = toBinary(ProviderConfigurationSpecificationSchema, specification());
    const extension = new BinaryWriter().tag(200, WireType.Varint).uint32(1).finish();
    const artifact = await envelope(new Uint8Array([...known, ...extension]));

    await expect(decodeProviderConfigurationArtifact(artifact, reader)).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.UnknownField,
    });
  });

  it('rejects nested unknown fields and unknown API-format enum values', async () => {
    const source = specification();
    source.modelSelection!.discovery!.$unknown = [{ no: 200, wireType: WireType.Varint, data: Uint8Array.of(1) }];
    await expect(
      decodeProviderConfigurationArtifact(
        await envelope(toBinary(ProviderConfigurationSpecificationSchema, source)),
        reader,
      ),
    ).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.UnknownField,
    });

    const futureFormat = specification();
    futureFormat.compatibility!.defaultFormats!.formats = [999 as ProviderApiFormat];
    await expect(
      decodeProviderConfigurationArtifact(
        await envelope(toBinary(ProviderConfigurationSpecificationSchema, futureFormat)),
        reader,
      ),
    ).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.UnknownEnum,
    });
  });

  it('rejects unknown envelope behavior and preserves caller-owned bytes on failure', async () => {
    const artifact = await createProviderConfigurationArtifact(specification(), sha256);
    artifact.$unknown = [{ no: 200, wireType: WireType.Varint, data: Uint8Array.of(1) }];
    const original = clone(ProviderConfigurationArtifactSchema, artifact);

    await expect(decodeProviderConfigurationArtifact(artifact, reader)).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.UnknownField,
    });
    expect(artifact).toEqual(original);
  });

  it('detects payload tampering before attempting protobuf decoding', async () => {
    const artifact = await createProviderConfigurationArtifact(specification(), sha256);
    artifact.configurationBytes = Uint8Array.of(255);

    await expect(decodeProviderConfigurationArtifact(artifact, reader)).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.DigestMismatch,
    });
  });

  it('rejects malformed payloads and envelope/payload version disagreement', async () => {
    await expect(decodeProviderConfigurationArtifact(await envelope(Uint8Array.of(255)), reader)).rejects.toMatchObject(
      {
        failure: ProviderConfigurationArtifactFailure.MalformedPayload,
      },
    );
    const source = specification();
    source.contractVersion = '2';
    await expect(
      decodeProviderConfigurationArtifact(
        await envelope(toBinary(ProviderConfigurationSpecificationSchema, source)),
        reader,
      ),
    ).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.VersionMismatch,
    });
  });

  it('requires the baseline feature and rejects duplicate feature declarations', async () => {
    const artifact = await createProviderConfigurationArtifact(specification(), sha256);
    artifact.requiredFeatures = [];
    await expect(decodeProviderConfigurationArtifact(artifact, reader)).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.InvalidEnvelope,
    });
    artifact.requiredFeatures = [
      create(ProviderConfigurationFeatureIdSchema, { value: providerConfigurationBaselineFeature }),
      create(ProviderConfigurationFeatureIdSchema, { value: providerConfigurationBaselineFeature }),
    ];
    await expect(decodeProviderConfigurationArtifact(artifact, reader)).rejects.toMatchObject({
      failure: ProviderConfigurationArtifactFailure.InvalidEnvelope,
    });
  });

  it('keeps a stable artifact when caller data changes during asynchronous hashing', async () => {
    const source = specification();
    const required = [providerConfigurationBaselineFeature];
    const artifact = await createProviderConfigurationArtifact(
      source,
      async (bytes) => {
        source.contractVersion = '2';
        required.push('example.unapproved-feature');
        return sha256(bytes);
      },
      required,
    );

    expect(artifact.specificationVersion).toBe('1');
    expect(artifact.requiredFeatures.map((feature) => feature.value)).toEqual([providerConfigurationBaselineFeature]);
    expect((await decodeProviderConfigurationArtifact(artifact, reader)).contractVersion).toBe('1');
  });

  it('reads an immutable snapshot even if the caller mutates the envelope during verification', async () => {
    const artifact = await createProviderConfigurationArtifact(specification(), sha256);
    const expected = clone(ProviderConfigurationArtifactSchema, artifact);
    const decoded = await decodeProviderConfigurationArtifact(artifact, {
      ...reader,
      sha256: async (bytes) => {
        artifact.configurationBytes.fill(255);
        artifact.configurationDigest!.value.fill(0);
        artifact.specificationVersion = '2';
        artifact.requiredFeatures = [];
        return sha256(bytes);
      },
    });

    expect(toBinary(ProviderConfigurationSpecificationSchema, decoded)).toEqual(expected.configurationBytes);
  });
});
