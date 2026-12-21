export const sessionEvents = new EventTarget();

export const sessionFetch: typeof fetch = async (url, init) => {
  const response = await fetch(url, {
    ...init,
    credentials: 'same-origin',
    mode: 'same-origin',
    redirect: 'error',
    cache: 'no-store',
  });
  // An upstream provider can also report a 401. Only the Console can confirm session expiry.
  if (response.status === 401 && !init?.signal?.aborted && url !== '/auth/session' && url !== '/auth/logout')
    sessionEvents.dispatchEvent(new Event('recheck'));
  return response;
};

export async function signOut(): Promise<void> {
  const response = await sessionFetch('/auth/logout', { method: 'POST', signal: AbortSignal.timeout(15_000) });
  if (response.status !== 204) throw new Error('Sign-out could not be confirmed.');
}
