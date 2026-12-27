import { LogInIcon, LogOutIcon } from 'lucide-react';
import { createContext, useContext, useEffect, useRef, useState, type ReactNode } from 'react';
import { flushSync } from 'react-dom';

import { DashboardCapabilities, readConsoleCapabilities } from '@/components/dashboard-capabilities';
import { PageHeader } from '@/components/page-header';
import { ThemeProvider } from '@/components/theme-provider';
import { Button } from '@/components/ui/button';
import { Card, CardContent, CardHeader, CardTitle } from '@/components/ui/card';
import { sessionEvents, sessionFetch, signOut } from '@/lib/console-session';
import { dashboardFeature, type DashboardFeature } from '@/lib/dashboard-features';
import {
  rememberDashboardPath,
  rememberSettingsView,
  takeDashboardPath,
  takeDashboardUrl,
} from '@/lib/dashboard-return';

// Hosted areas can run independently of Provider Settings.
const hostedModules: readonly DashboardFeature[] = ['provider-settings', 'board', 'workflows'];

type Session =
  | 'checking'
  | 'suspended'
  | { features: ReadonlySet<DashboardFeature> }
  | 'anonymous'
  | 'expired'
  | 'denied'
  | 'unavailable'
  | 'signing-out'
  | 'sign-out-failed'
  | 'changed'
  | 'signed-out';

function useConsoleSession(hosted: boolean) {
  const [session, setSession] = useState<Session>('checking');
  const channel = useRef<BroadcastChannel | null>(null);
  // The first session this page showed. Its data belongs to that session until a reload.
  const shown = useRef<string>(undefined);

  useEffect(() => {
    const hide = () => flushSync(() => setSession('suspended'));
    const restore = (event: PageTransitionEvent) => {
      if (event.persisted) setSession('checking');
    };
    window.addEventListener('pagehide', hide);
    window.addEventListener('pageshow', restore);
    if (typeof BroadcastChannel !== 'undefined') {
      channel.current = new BroadcastChannel('trogonai-console-session');
      channel.current.onmessage = ({ data }) => {
        if (data === 'signed-out') setSession('signed-out');
      };
    }
    return () => {
      window.removeEventListener('pagehide', hide);
      window.removeEventListener('pageshow', restore);
      channel.current?.close();
      channel.current = null;
    };
  }, []);

  const observing = session === 'checking' || typeof session === 'object';
  useEffect(() => {
    if (!observing) return;
    let request: AbortController | undefined;
    let expiry: ReturnType<typeof setTimeout> | undefined;
    const check = async () => {
      request?.abort();
      request = new AbortController();
      const { signal } = request;
      const started = performance.now();
      try {
        const response = await sessionFetch('/auth/session', {
          method: 'POST',
          signal: AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
        });
        if (signal.aborted) return;
        if (response.status === 403) return setSession('denied');
        if (response.status === 401) {
          const denied = new URLSearchParams(window.location.search).get('signin') === 'denied';
          return setSession((current) => (typeof current === 'object' ? 'expired' : denied ? 'denied' : 'anonymous'));
        }
        const ttl = response.headers.get('x-trogonai-session-seconds');
        if (response.status !== 204 || !ttl || !/^-?\d{1,4}$/.test(ttl) || Number(ttl) > 3600)
          return setSession('unavailable');
        const tag = response.headers.get('trogonai-session') ?? undefined;
        if (shown.current && tag !== shown.current) return setSession('changed');
        shown.current = tag;
        const expiresAt = started + Number(ttl) * 1000;
        if (expiresAt <= performance.now()) return setSession('expired');
        const features = await readConsoleCapabilities(
          AbortSignal.any([signal, AbortSignal.timeout(15_000)]),
          hosted ? hostedModules : undefined,
        );
        if (signal.aborted) return;
        const remaining = expiresAt - performance.now();
        if (remaining <= 0) return setSession('expired');
        if (!hosted && expiry === undefined) {
          const destination = takeDashboardPath(features);
          if (destination) {
            setSession('suspended');
            // The saved value can supply a route, never the scheme or host.
            const target = new URL(window.location.origin);
            target.pathname = destination;
            window.location.replace(target.href);
            return;
          }
        }
        if (hosted && expiry === undefined) {
          const destination = takeDashboardUrl(true);
          if (destination) {
            setSession('suspended');
            window.location.replace(destination);
            return;
          }
        }
        clearTimeout(expiry);
        expiry = setTimeout(() => setSession('expired'), remaining);
        setSession({ features });
      } catch {
        if (!signal.aborted) setSession('unavailable');
      }
    };
    void check();
    const visible = () => {
      if (!document.hidden) void check();
    };
    window.addEventListener('focus', visible);
    document.addEventListener('visibilitychange', visible);
    sessionEvents.addEventListener('recheck', check);
    return () => {
      request?.abort();
      clearTimeout(expiry);
      sessionEvents.removeEventListener('recheck', check);
      window.removeEventListener('focus', visible);
      document.removeEventListener('visibilitychange', visible);
    };
  }, [hosted, observing]);

  const logout = async () => {
    setSession('signing-out');
    try {
      const outcome = await signOut(shown.current);
      if (outcome === 'signed-out') channel.current?.postMessage('signed-out');
      setSession(outcome);
    } catch {
      setSession('sign-out-failed');
    }
  };

  return { session, tag: shown.current, logout, retry: () => setSession('checking') };
}

export const ConsoleSessionTag = createContext<string | undefined>(undefined);

const SignOutContext = createContext<(() => Promise<void>) | null>(null);

export function useConsoleSignOut() {
  return useContext(SignOutContext);
}

export function ConsoleSignOut() {
  const logout = useConsoleSignOut();
  if (!logout) return null;
  return (
    <Button type="button" variant="ghost" title="Sign out of the Console only" onClick={logout}>
      <LogOutIcon aria-hidden="true" /> Sign out
    </Button>
  );
}

function signInHeader(hosted: boolean, page: DashboardFeature | undefined) {
  if (!hosted) return { title: 'LLM Gateway', description: 'Sign in to manage provider connections.' };
  if (page === 'board') return { title: 'Board', description: 'Sign in to view your boards and track issues.' };
  if (page === 'workflows')
    return { title: 'Workflows', description: 'Sign in to manage recipes and review workflow runs.' };
  return { title: 'Provider settings', description: 'Sign in to manage provider connections and project credentials.' };
}

export function ConsoleSession({ children, hosted = false }: { children: ReactNode; hosted?: boolean }) {
  const { session, tag, logout, retry } = useConsoleSession(hosted);
  const page = dashboardFeature(window.location.pathname);
  if (typeof session === 'object') {
    const { features } = session;
    return (
      <SignOutContext value={logout}>
        <DashboardCapabilities value={features} key={[...features].sort().join(',')}>
          {page && features.has(page) ? (
            <ConsoleSessionTag value={tag}>{children}</ConsoleSessionTag>
          ) : (
            <main className="flex items-center justify-center gap-3 p-6">
              <p role="alert">This page is unavailable.</p>
              {features.has('provider-settings') ? (
                <a href="/provider-settings" className="underline">
                  Provider settings
                </a>
              ) : (
                <a href={features.has('board') ? '/boards' : '/workflows'} className="underline">
                  {features.has('board') ? 'Board' : 'Workflows'}
                </a>
              )}
              <ConsoleSignOut />
            </main>
          )}
        </DashboardCapabilities>
      </SignOutContext>
    );
  }

  return (
    <ThemeProvider>
      <main className="mx-auto flex max-w-2xl flex-col gap-6 px-4 py-8 sm:px-6 sm:py-12">
        <PageHeader
          eyebrow={hosted ? 'TrogonAI Console' : 'TrogonAI Console · Local'}
          {...signInHeader(hosted, page)}
        />
        {session === 'checking' || session === 'suspended' || session === 'signing-out' ? (
          <p className="text-muted-foreground text-sm" role="status">
            {session === 'signing-out' ? 'Signing out…' : 'Checking your Console session…'}
          </p>
        ) : (
          <Card>
            <CardHeader>
              <CardTitle>Console access</CardTitle>
            </CardHeader>
            <CardContent className="flex flex-col items-start gap-3 text-sm">
              {session === 'unavailable' || session === 'sign-out-failed' ? (
                <>
                  <p role="alert" className="text-danger-ink">
                    {session === 'unavailable'
                      ? 'Could not verify your Console session. Try again.'
                      : 'Could not confirm sign-out. Your Console session may still be active.'}
                  </p>
                  <Button type="button" variant="outline" onClick={session === 'unavailable' ? retry : logout}>
                    {session === 'unavailable' ? 'Try again' : 'Retry sign-out'}
                  </Button>
                </>
              ) : session === 'changed' ? (
                <>
                  <p role="alert">You signed in again in another tab. Reload to continue with that session.</p>
                  <Button type="button" variant="outline" onClick={() => window.location.reload()}>
                    Reload
                  </Button>
                </>
              ) : (
                <>
                  {session === 'denied' && (
                    <p role="alert" className="text-danger-ink">
                      Sign-in failed. Try again or use {hosted ? 'an' : 'a Keycloak'} account with access to this
                      Console.
                    </p>
                  )}
                  {session === 'expired' && <p role="status">Your Console session expired.</p>}
                  {session === 'signed-out' && (
                    <p role="status">
                      You’re signed out of the Console. This leaves your {hosted ? 'identity provider' : 'Keycloak'}{' '}
                      session open.
                    </p>
                  )}
                  {!hosted && (
                    <p>
                      If you have an active Keycloak session, you can continue without signing in again. Otherwise,
                      Keycloak will ask you to sign in.
                    </p>
                  )}
                  <form
                    className="flex flex-wrap gap-2"
                    method="post"
                    action="/auth/login"
                    onSubmit={
                      hosted
                        ? () => {
                            rememberSettingsView(window.location.search === '?view=personal');
                            rememberDashboardPath(true);
                          }
                        : () => rememberDashboardPath()
                    }
                  >
                    <Button type="submit">
                      <LogInIcon aria-hidden="true" /> {hosted ? 'Sign in' : 'Continue with Keycloak'}
                    </Button>
                    {!hosted && (session === 'denied' || session === 'signed-out') && (
                      <Button type="submit" variant="outline" name="prompt" value="login">
                        Use a different Keycloak account
                      </Button>
                    )}
                  </form>
                  {!hosted && (
                    <p className="text-muted-foreground text-xs">
                      Your connections stay saved and authorized workers can keep running while you’re signed out.
                    </p>
                  )}
                </>
              )}
            </CardContent>
          </Card>
        )}
      </main>
    </ThemeProvider>
  );
}
