export type NatsAdministrationAuthorization =
  | { readonly kind: 'allowed'; readonly principal: string }
  | { readonly kind: 'denied'; readonly reason: 'unauthenticated' | 'forbidden' };

export function allowedNatsAdministrationPrincipal(principal: string): NatsAdministrationAuthorization {
  return { kind: 'allowed', principal };
}
