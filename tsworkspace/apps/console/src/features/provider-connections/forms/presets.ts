import { AuthorizationScheme, OpenAiOutputLimitField, ProviderAccessScope, ProviderProtocol } from '@trogonai/proto';

import { emptyBindingValues } from './binding';
import { emptyModelRow, emptyRegistrationValues, type RegistrationFormValues } from './registration';

export interface Preset {
  readonly key: string;
  readonly label: string;
  readonly setupHint?: string;
  readonly values: Partial<RegistrationFormValues>;
}

function managedModel(identifier: string) {
  return { ...emptyModelRow, identifier, pinModelId: identifier };
}

const existingPresets: readonly Preset[] = [
  {
    key: 'openai',
    label: 'OpenAI',
    values: {
      providerId: 'openai',
      endpointKind: 'network',
      baseUrl: 'https://api.openai.com/v1',
      accessScope: ProviderAccessScope.MANAGED,
      models: [managedModel('gpt-4.1')],
      protocols: [ProviderProtocol.OPENAI_CHAT_COMPLETIONS, ProviderProtocol.OPENAI_RESPONSES],
      outputLimit: OpenAiOutputLimitField.MAX_COMPLETION_TOKENS,
      binding: {
        ...emptyBindingValues,
        authenticationKind: 'stored-api-key',
        authorization: AuthorizationScheme.BEARER_TOKEN,
      },
    },
  },
  {
    key: 'anthropic',
    label: 'Anthropic',
    values: {
      providerId: 'anthropic',
      endpointKind: 'network',
      baseUrl: 'https://api.anthropic.com',
      accessScope: ProviderAccessScope.MANAGED,
      models: [managedModel('claude-sonnet-4-20250514')],
      protocols: [ProviderProtocol.ANTHROPIC_MESSAGES],
      outputLimit: OpenAiOutputLimitField.UNSPECIFIED,
      binding: {
        ...emptyBindingValues,
        authenticationKind: 'stored-api-key',
        authorization: AuthorizationScheme.X_API_KEY,
      },
    },
  },
  {
    key: 'gemini',
    label: 'Google AI Studio',
    values: {
      providerId: 'google-gemini',
      endpointKind: 'network',
      baseUrl: 'https://generativelanguage.googleapis.com/v1beta',
      accessScope: ProviderAccessScope.MANAGED,
      models: [managedModel('gemini-2.0-flash')],
      protocols: [ProviderProtocol.GEMINI_GENERATE_CONTENT],
      outputLimit: OpenAiOutputLimitField.UNSPECIFIED,
      binding: {
        ...emptyBindingValues,
        authenticationKind: 'stored-api-key',
        authorization: AuthorizationScheme.X_GOOG_API_KEY,
      },
    },
  },
  {
    key: 'bedrock',
    label: 'AWS Bedrock',
    values: {
      providerId: 'bedrock',
      endpointKind: 'network',
      baseUrl: 'https://bedrock-runtime.us-east-1.amazonaws.com',
      accessScope: ProviderAccessScope.MANAGED,
      models: [managedModel('anthropic.claude-sonnet-4-20250514-v1:0')],
      protocols: [ProviderProtocol.BEDROCK_CONVERSE, ProviderProtocol.BEDROCK_MODEL_INVOKE],
      outputLimit: OpenAiOutputLimitField.UNSPECIFIED,
      binding: {
        ...emptyBindingValues,
        authenticationKind: 'stored-api-key',
        authorization: AuthorizationScheme.BEARER_TOKEN,
      },
    },
  },
  {
    key: 'cloudflare-ai-gateway',
    label: 'Cloudflare AI Gateway',
    values: {
      providerId: 'cloudflare-ai-gateway',
      endpointKind: 'network',
      baseUrl: 'https://gateway.ai.cloudflare.com/v1/ACCOUNT/GATEWAY',
      accessScope: ProviderAccessScope.GATEWAY_ONLY,
      models: [{ ...emptyModelRow, identifier: 'openai/gpt-4o-mini' }],
      protocols: [ProviderProtocol.OPENAI_CHAT_COMPLETIONS],
      outputLimit: OpenAiOutputLimitField.INFER_FROM_MODEL,
      binding: {
        ...emptyBindingValues,
        authenticationKind: 'gateway',
        gatewayMode: 'configured-key',
        authorization: AuthorizationScheme.CLOUDFLARE_AI_GATEWAY,
      },
    },
  },
  {
    key: 'local',
    label: 'Local deployment',
    values: {
      providerId: 'ollama',
      endpointKind: 'deployment-local',
      endpointId: 'ollama-local',
      accessScope: ProviderAccessScope.MANAGED,
      models: [managedModel('llama3.1:8b')],
      protocols: [ProviderProtocol.OPENAI_CHAT_COMPLETIONS],
      outputLimit: OpenAiOutputLimitField.UNSPECIFIED,
      binding: { ...emptyBindingValues, authenticationKind: 'deployment-no-credential' },
    },
  },
];

function existingPreset(key: string): Preset {
  const preset = existingPresets.find((preset) => preset.key === key);
  if (!preset) throw new Error(`Unknown provider preset: ${key}`);
  return preset;
}

function openAiCompatiblePreset({
  key,
  label,
  providerId,
  baseUrl,
  accessScope = ProviderAccessScope.MANAGED,
}: {
  key: string;
  label: string;
  providerId: string;
  baseUrl: string;
  accessScope?: ProviderAccessScope;
}): Preset {
  return {
    key,
    label,
    values: {
      providerId,
      endpointKind: 'network',
      baseUrl,
      accessScope,
      models: [{ ...emptyModelRow }],
      protocols: [ProviderProtocol.OPENAI_CHAT_COMPLETIONS],
      outputLimit: OpenAiOutputLimitField.INFER_FROM_MODEL,
      binding: {
        ...emptyBindingValues,
        authenticationKind: accessScope === ProviderAccessScope.GATEWAY_ONLY ? 'gateway' : 'stored-api-key',
        gatewayMode: accessScope === ProviderAccessScope.GATEWAY_ONLY ? 'override-key' : 'configured-key',
        authorization: AuthorizationScheme.BEARER_TOKEN,
      },
    },
  };
}

export const defaultProviderPresets: readonly Preset[] = [
  existingPreset('anthropic'),
  existingPreset('bedrock'),
  openAiCompatiblePreset({
    key: 'crusoe',
    label: 'Crusoe',
    providerId: 'crusoe',
    baseUrl: 'https://api.inference.crusoecloud.com/v1',
  }),
  {
    key: 'gemini-enterprise',
    label: 'Gemini Enterprise Agent Platform',
    setupHint: 'This managed route is fixed to Google Cloud project straw-hat-platform-staging in us-central1',
    values: {
      providerId: 'google-vertex',
      endpointKind: 'network',
      baseUrl:
        'https://us-central1-aiplatform.googleapis.com/v1/projects/straw-hat-platform-staging/locations/us-central1/publishers/google',
      accessScope: ProviderAccessScope.MANAGED,
      models: [managedModel('gemini-2.5-flash')],
      protocols: [ProviderProtocol.GOOGLE_GENERATE_CONTENT],
      outputLimit: OpenAiOutputLimitField.UNSPECIFIED,
      binding: {
        ...emptyBindingValues,
        authenticationKind: 'stored-api-key',
        authorization: AuthorizationScheme.BEARER_TOKEN,
      },
    },
  },
  existingPreset('gemini'),
  openAiCompatiblePreset({
    key: 'mistral',
    label: 'Mistral AI',
    providerId: 'mistral',
    baseUrl: 'https://api.mistral.ai/v1',
  }),
  openAiCompatiblePreset({
    key: 'ollama-cloud',
    label: 'Ollama Cloud',
    providerId: 'ollama-cloud',
    baseUrl: 'https://ollama.com/v1',
  }),
  existingPreset('openai'),
  openAiCompatiblePreset({
    key: 'openrouter',
    label: 'OpenRouter',
    providerId: 'openrouter',
    baseUrl: 'https://openrouter.ai/api/v1',
    accessScope: ProviderAccessScope.GATEWAY_ONLY,
  }),
  {
    key: 'test-harness',
    label: 'Test Harness',
    setupHint: 'Configure your deployment test endpoint',
    values: {
      providerId: 'test-harness',
      endpointKind: 'deployment-local',
      endpointId: '',
      accessScope: ProviderAccessScope.MANAGED,
      models: [{ ...emptyModelRow }],
      protocols: [ProviderProtocol.OPENAI_CHAT_COMPLETIONS],
      outputLimit: OpenAiOutputLimitField.UNSPECIFIED,
      binding: { ...emptyBindingValues, authenticationKind: 'deployment-no-credential' },
    },
  },
  openAiCompatiblePreset({
    key: 'vercel-ai-gateway',
    label: 'Vercel AI Gateway',
    providerId: 'vercel-ai-gateway',
    baseUrl: 'https://ai-gateway.vercel.sh/v1',
    accessScope: ProviderAccessScope.GATEWAY_ONLY,
  }),
];

export const presets: readonly Preset[] = [
  ...defaultProviderPresets,
  existingPreset('cloudflare-ai-gateway'),
  existingPreset('local'),
];

export function applyPreset(current: RegistrationFormValues, preset: Preset): RegistrationFormValues {
  return {
    ...emptyRegistrationValues,
    ...preset.values,
    baseUrl: preset.values.baseUrl ?? '',
    endpointId: preset.values.endpointId ?? '',
    connectionId: current.connectionId,
    parentNodeId: current.parentNodeId,
    displayName: current.displayName,
    description: current.description,
    preference: current.preference,
    eligibility: current.eligibility,
    binding: {
      ...(preset.values.binding ?? emptyBindingValues),
      bindingId: current.binding.bindingId,
      secretRef: current.binding.secretRef,
    },
  };
}
