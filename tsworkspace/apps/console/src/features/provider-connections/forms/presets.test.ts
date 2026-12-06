import { AuthorizationScheme } from '@trogonai/proto';
import { describe, expect, it } from 'vitest';

import { presets } from './presets';

// Google Cloud reads Authorization: Bearer as an OAuth access token; API keys
// belong in the x-goog-api-key header.
describe('Google provider presets', () => {
  it.each(['gemini', 'gemini-enterprise'])('send the stored API key in x-goog-api-key for %s', (key) => {
    const binding = presets.find((preset) => preset.key === key)?.values.binding;

    expect(binding?.authenticationKind).toBe('stored-api-key');
    expect(binding?.authorization).toBe(AuthorizationScheme.X_GOOG_API_KEY);
  });
});
