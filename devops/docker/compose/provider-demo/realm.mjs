export const realmName = 'trogonai';
export const clientId = 'trogonai-console';
export const ownerUsername = 'billy';

export function issuerURL() {
  const port = process.env.PROVIDER_SIGN_IN_PORT ?? '18447';
  if (!/^[1-9]\d{3,4}$/.test(port) || +port < 1024 || +port > 65535) throw new Error();
  return 'https://login.localhost:' + port + '/realms/' + realmName;
}

function user(username, id) {
  if (typeof id !== 'string' || !/^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/.test(id))
    throw new Error('Invalid demo subject');
  return {
    id,
    username,
    enabled: true,
    email: username + '@example.invalid',
    emailVerified: true,
    firstName: 'Console',
    lastName: username,
    // Keycloak resolves the Compose variable while importing the local realm.
    credentials: [{ type: 'password', value: '${TROGONAI_DEMO_PASSWORD}', temporary: false }],
  };
}

export function realm(origin, subject, otherSubject) {
  if (!/^https:\/\/localhost:\d+$/.test(origin) || new URL(origin).origin !== origin) throw new Error('Invalid origin');
  const users = [user(ownerUsername, subject)];
  if (otherSubject !== undefined) {
    if (subject === otherSubject) throw new Error('Duplicate demo subject');
    users.push(user('other', otherSubject));
  }
  return {
    realm: realmName,
    enabled: true,
    displayName: 'TrogonAI Console',
    sslRequired: 'all',
    registrationAllowed: false,
    resetPasswordAllowed: false,
    loginWithEmailAllowed: false,
    editUsernameAllowed: false,
    bruteForceProtected: true,
    accessTokenLifespan: 3600,
    clients: [
      {
        clientId,
        name: 'TrogonAI Console',
        enabled: true,
        protocol: 'openid-connect',
        publicClient: true,
        standardFlowEnabled: true,
        directAccessGrantsEnabled: false,
        implicitFlowEnabled: false,
        serviceAccountsEnabled: false,
        redirectUris: [origin + '/auth/callback'],
        webOrigins: [],
        attributes: { 'pkce.code.challenge.method': 'S256', 'use.refresh.tokens': 'false' },
      },
    ],
    users,
  };
}
