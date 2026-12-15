import { Code, ConnectError } from '@connectrpc/connect';
import { useCallback, useEffect, useRef, useState } from 'react';
import { flushSync } from 'react-dom';

import type { SecretRefId } from '@/features/secrets/domain/secret-ref';

import { listReferences, signOut } from './directory';

type State =
  | { kind: 'idle' | 'loading' | 'signing-out' | 'signed-out' | 'sign-in' }
  | { kind: 'failed'; message: string }
  | { kind: 'loaded'; references: SecretRefId[] };

function failed(error: unknown): State {
  switch (ConnectError.from(error).code) {
    case Code.Unauthenticated:
      return { kind: 'sign-in' };
    case Code.PermissionDenied:
      return { kind: 'failed', message: 'You do not have access to this project. Check the ID or switch accounts.' };
    case Code.InvalidArgument:
      return { kind: 'failed', message: 'Check the project ID and try again.' };
    default:
      return { kind: 'failed', message: 'Could not load credentials. Try again.' };
  }
}

export function useDirectory() {
  const [project, setProject] = useState('');
  const [state, setState] = useState<State>({ kind: 'idle' });
  const current = useRef<AbortController | null>(null);
  const channel = useRef<BroadcastChannel | null>(null);

  const clear = useCallback((nextProject = '') => {
    current.current?.abort();
    setProject(nextProject);
    setState((previous) => (previous.kind === 'signing-out' ? previous : { kind: 'idle' }));
  }, []);

  useEffect(() => {
    // Remove references before the browser freezes a page for back/forward navigation.
    const hide = () => flushSync(() => clear());
    const restore = (event: PageTransitionEvent) => {
      if (event.persisted) hide();
    };
    const onVisibility = () => {
      if (document.hidden) hide();
    };
    window.addEventListener('pagehide', hide);
    window.addEventListener('pageshow', restore);
    document.addEventListener('visibilitychange', onVisibility);

    // A login callback can replace the HttpOnly session in a different tab.
    if (typeof BroadcastChannel !== 'undefined') {
      channel.current = new BroadcastChannel('trogonai-provider-settings');
      channel.current.onmessage = () => clear();
      channel.current.postMessage('invalidate');
    }
    return () => {
      current.current?.abort();
      channel.current?.close();
      channel.current = null;
      window.removeEventListener('pagehide', hide);
      window.removeEventListener('pageshow', restore);
      document.removeEventListener('visibilitychange', onVisibility);
    };
  }, [clear]);

  const lookup = async () => {
    if (!project.trim() || state.kind === 'signing-out') return;
    current.current?.abort();
    const request = new AbortController();
    current.current = request;
    setState({ kind: 'loading' });
    try {
      const references = await listReferences(project.trim(), request.signal);
      if (!request.signal.aborted) setState({ kind: 'loaded', references });
    } catch (error) {
      if (!request.signal.aborted) setState(failed(error));
    }
  };

  const logout = async () => {
    clear();
    channel.current?.postMessage('invalidate');
    setState({ kind: 'signing-out' });
    try {
      await signOut();
      channel.current?.postMessage('invalidate');
      setState({ kind: 'signed-out' });
    } catch {
      setState({ kind: 'failed', message: 'Sign-out could not be confirmed. Please try signing out again.' });
    }
  };

  return { state, project, clear, lookup, logout };
}
