import { countryName } from './countries';

/** A structured contact address. Every part may be empty; a country is an ISO 3166-1 alpha-2 code or ''. */
export interface PostalAddress {
  readonly lines: readonly string[];
  readonly locality: string;
  readonly region: string;
  readonly postalCode: string;
  readonly countryCode: string;
}

export const emptyAddress: PostalAddress = { lines: [], locality: '', region: '', postalCode: '', countryCode: '' };

/** The address with every part trimmed and blank lines dropped. */
export function normalizeAddress(address: PostalAddress): PostalAddress {
  return {
    lines: address.lines.map((line) => line.trim()).filter((line) => line !== ''),
    locality: address.locality.trim(),
    region: address.region.trim(),
    postalCode: address.postalCode.trim(),
    countryCode: address.countryCode.trim().toUpperCase(),
  };
}

/*
 * Mutable profile records. Usernames, contact fields, cardholder names and billing
 * addresses live here and are named on events only by `profileId`. They are not
 * secret material, but they are PII, so they stay out of the event log.
 */
export type Profile =
  | { readonly kind: 'login'; readonly username: string }
  | {
      readonly kind: 'payment_card';
      readonly cardholderName: string;
      readonly nickname: string;
      readonly billingAddress: string;
    }
  | {
      readonly kind: 'contact';
      readonly name: string;
      readonly email: string;
      readonly phone: string;
      readonly address: PostalAddress;
    };

export function profileFields(
  profile: Profile | undefined,
): readonly { readonly label: string; readonly value: string }[] {
  if (!profile) return [];
  const rows: [string, string][] =
    profile.kind === 'login'
      ? [['Username or email', profile.username]]
      : profile.kind === 'payment_card'
        ? [
            ['Name on card', profile.cardholderName],
            ['Nickname', profile.nickname],
            ['Billing address', profile.billingAddress],
          ]
        : [
            ['Name', profile.name],
            ['Email', profile.email],
            ['Phone', profile.phone],
            ['Address', profile.address.lines.join(', ')],
            ['City', profile.address.locality],
            ['Region', profile.address.region],
            ['Postal code', profile.address.postalCode],
            ['Country', profile.address.countryCode === '' ? '' : countryName(profile.address.countryCode)],
          ];
  return rows.filter(([, value]) => value.trim() !== '').map(([label, value]) => ({ label, value }));
}
