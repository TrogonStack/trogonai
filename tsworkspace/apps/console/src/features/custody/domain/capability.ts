import { KeyCapability } from '@trogonai/proto';

export const keyCapabilityLabels: Record<KeyCapability, string> = {
  [KeyCapability.UNSPECIFIED]: 'Unknown capability',
  [KeyCapability.ENVELOPE_WRAPPING]: 'Envelope wrapping',
  [KeyCapability.JWS_SIGNING]: 'JWS signing',
};

export const keyCapabilityDescriptions: Record<KeyCapability, string> = {
  [KeyCapability.UNSPECIFIED]: '',
  [KeyCapability.ENVELOPE_WRAPPING]:
    'Wraps and unwraps data-encryption keys under authenticated data. It is the only capability the platform requires today.',
  [KeyCapability.JWS_SIGNING]: 'Signs JWS payloads with a named key version.',
};
