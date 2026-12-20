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
      readonly address: string;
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
            ['Address', profile.address],
          ];
  return rows.filter(([, value]) => value.trim() !== '').map(([label, value]) => ({ label, value }));
}
