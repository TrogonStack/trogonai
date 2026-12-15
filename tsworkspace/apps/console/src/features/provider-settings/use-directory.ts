import { Code, ConnectError } from '@connectrpc/connect';
import { useCallback, useEffect, useRef, useState } from 'react';
import { flushSync } from 'react-dom';

import { parseSecretRefId, type SecretRefId } from '@/features/secrets/domain/secret-ref';

import { type ConnectionStatus, enrollReference, listReferences, readConnectionStatus, signOut } from './directory';

type State =
  | { kind: 'idle' | 'loading' | 'enrolling' | 'enrolled' | 'checking' | 'signing-out' | 'signed-out' | 'sign-in' }
  | { kind: 'failed' | 'enrollment-failed' | 'status-failed'; message: string }
  | { kind: 'checked'; status: ConnectionStatus }
  | { kind: 'loaded'; references: SecretRefId[] };

function statusFailed(error: unknown): State {
  switch (ConnectError.from(error).code) {
    case Code.Unauthenticated:
      return { kind: 'sign-in' };
    case Code.PermissionDenied:
    case Code.NotFound:
      return {
        kind: 'status-failed',
        message: 'Connection unavailable for this project. Check the IDs and your access.',
      };
    default:
      return { kind: 'status-failed', message: 'Could not check the connection. Try again.' };
  }
}

function enrollmentFailed(error: unknown): State {
  switch (ConnectError.from(error).code) {
    case Code.Unauthenticated:
      return { kind: 'sign-in' };
    case Code.PermissionDenied:
      return {
        kind: 'enrollment-failed',
        message: 'You need permission to enroll this credential. Check with your operator.',
      };
    case Code.InvalidArgument:
    case Code.FailedPrecondition:
    case Code.NotFound:
      return {
        kind: 'enrollment-failed',
        message: 'Check the project ID and reference against the approved enrollment plan.',
      };
    default:
      return {
        kind: 'enrollment-failed',
        message: 'Enrollment could not be confirmed. Retry with the same reference for the same project.',
      };
  }
}

function failed(error: unknown): State {
  switch (ConnectError.from(error).code) {
    case Code.Unauthenticated:
      return { kind: 'sign-in' };
    case Code.PermissionDenied:
      return {
        kind: 'failed',
        message: 'You do not have access to list credentials for this project. Check the ID or switch accounts.',
      };
    case Code.InvalidArgument:
      return { kind: 'failed', message: 'Check the project ID and try again.' };
    default:
      return { kind: 'failed', message: 'Could not load credentials. Try again.' };
  }
}

export function useDirectory() {
  const [project, setProject] = useState('');
  const [reference, setReference] = useState('');
  const [connectionId, setConnectionId] = useState('');
  const [state, setState] = useState<State>({ kind: 'idle' });
  const current = useRef<AbortController | null>(null);
  const channel = useRef<BroadcastChannel | null>(null);
  const parentNodeId = project.trim();
  const invalidProject = new TextEncoder().encode(parentNodeId).length > 256 || /\p{Cs}/u.test(parentNodeId);
  const invalidConnection =
    new TextEncoder().encode(connectionId).length > 256 || /[\s\p{Cc}\p{Cs}.*>]/u.test(connectionId);
  const secretRef = parseSecretRefId(reference);
  const signedOut = state.kind === 'sign-in' || state.kind === 'signed-out';
  const busy =
    state.kind === 'signing-out' || state.kind === 'enrolling' || state.kind === 'loading' || state.kind === 'checking';
  const canLookup = !!parentNodeId && !invalidProject && !busy;
  const canEnroll = canLookup && !signedOut && !!secretRef;
  const canCheck = canLookup && !signedOut && !!connectionId && !invalidConnection;

  const clear = useCallback((nextProject = '') => {
    current.current?.abort();
    setProject(nextProject);
    setReference('');
    setConnectionId('');
    setState((previous) =>
      previous.kind === 'signing-out' || previous.kind === 'signed-out' || previous.kind === 'sign-in'
        ? previous
        : { kind: 'idle' },
    );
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

  const run = async (
    kind: 'loading' | 'enrolling' | 'checking',
    operation: (signal: AbortSignal) => Promise<State>,
    failure: (error: unknown) => State,
  ) => {
    current.current?.abort();
    const request = new AbortController();
    current.current = request;
    setState({ kind });
    let next: State;
    try {
      next = await operation(request.signal);
    } catch (error) {
      next = failure(error);
    }
    if (request.signal.aborted) return;
    if (next.kind === 'sign-in') setConnectionId('');
    if (next.kind === 'sign-in' || next.kind === 'enrolled') setReference('');
    setState(next);
  };

  const lookup = () => {
    if (!canLookup) return;
    return run(
      'loading',
      async (signal) => ({ kind: 'loaded', references: await listReferences(parentNodeId, signal) }),
      failed,
    );
  };

  const editConnection = (value: string) => {
    setConnectionId(value);
    if (state.kind === 'checking') current.current?.abort();
    if (state.kind === 'checking' || state.kind === 'checked' || state.kind === 'status-failed') {
      setState({ kind: 'idle' });
    }
  };

  const check = () => {
    if (!canCheck) return;
    return run(
      'checking',
      async (signal) => ({ kind: 'checked', status: await readConnectionStatus(parentNodeId, connectionId, signal) }),
      statusFailed,
    );
  };

  const editReference = (value: string) => {
    setReference(value);
    if (state.kind === 'enrolled' || state.kind === 'enrollment-failed') setState({ kind: 'idle' });
  };

  const enroll = () => {
    if (!canEnroll || !secretRef) return;
    return run(
      'enrolling',
      async (signal) => {
        await enrollReference(parentNodeId, secretRef, signal);
        return { kind: 'enrolled' };
      },
      enrollmentFailed,
    );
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

  return {
    state,
    project,
    invalidProject,
    connectionId,
    invalidConnection,
    canCheck,
    editConnection,
    check,
    reference,
    invalidReference: !!reference && !secretRef,
    signedOut,
    canLookup,
    canEnroll,
    clear,
    lookup,
    editReference,
    enroll,
    logout,
  };
}
