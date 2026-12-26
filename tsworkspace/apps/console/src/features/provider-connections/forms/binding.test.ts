import { AuthorizationScheme, ProviderProtocol } from '@trogonai/proto';
import { describe, expect, it } from 'vitest';

import { defaultAuthorization, emptyBindingValues, withProtocolAuthorization } from './binding';

describe('defaultAuthorization', () => {
  it.each([
    [[ProviderProtocol.OPENAI_CHAT_COMPLETIONS], AuthorizationScheme.BEARER_TOKEN],
    [[ProviderProtocol.ANTHROPIC_MESSAGES], AuthorizationScheme.X_API_KEY],
    [[ProviderProtocol.GEMINI_GENERATE_CONTENT], AuthorizationScheme.X_GOOG_API_KEY],
    [[ProviderProtocol.GOOGLE_GENERATE_CONTENT], AuthorizationScheme.BEARER_TOKEN],
    [[ProviderProtocol.GEMINI_GENERATE_CONTENT, ProviderProtocol.GOOGLE_GENERATE_CONTENT], undefined],
    [[ProviderProtocol.ANTHROPIC_MESSAGES, ProviderProtocol.OPENAI_CHAT_COMPLETIONS], undefined],
    [[], undefined],
  ])('maps %j to %j', (protocols, expected) => {
    expect(defaultAuthorization(protocols)).toBe(expected);
  });
});

describe('withProtocolAuthorization', () => {
  it('leaves gateway bindings alone', () => {
    const gateway = { ...emptyBindingValues, authenticationKind: 'gateway' as const };
    expect(withProtocolAuthorization(gateway, [ProviderProtocol.GEMINI_GENERATE_CONTENT])).toBe(gateway);
  });
});
