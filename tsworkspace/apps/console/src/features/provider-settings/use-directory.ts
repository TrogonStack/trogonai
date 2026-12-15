import { Code, ConnectError } from '@connectrpc/connect';
import { useCallback, useEffect, useRef, useState } from 'react';
import { flushSync } from 'react-dom';

import { parseSecretRefId, type SecretRefId } from '@/features/secrets/domain/secret-ref';

import {
  type ConnectionStatus,
  type Revocation,
  enrollReference,
  listReferences,
  readConnectionStatus,
  revokeConnection,
  signOut,
} from './directory';

type State =
  | {
      kind:
        | 'idle'
        | 'loading'
        | 'enrolling'
        | 'enrolled'
        | 'checking'
        | 'revoking'
        | 'signing-out'
        | 'signed-out'
        | 'sign-in';
    }
  | { kind: 'failed' | 'enrollment-failed' | 'status-failed'; message: string }
  | { kind: 'checked' | 'confirming'; status: ConnectionStatus }
  | { kind: 'unconfirmed'; command: Revocation }
  | { kind: 'loaded'; references: SecretRefId[] };

function revocationFailed(error: unknown, command: Revocation): State {
  switch (ConnectError.from(error).code) {
    case Code.Unauthenticated:
      return { kind: 'sign-in' };
    case Code.PermissionDenied:
      return {
        kind: 'status-failed',
        message: 'You need permission to revoke this connection. Check the connection again after requesting access.',
      };
    case Code.InvalidArgument:
    case Code.NotFound:
    case Code.Aborted:
    case Code.FailedPrecondition:
    case Code.AlreadyExists:
    case Code.OutOfRange:
      return {
        kind: 'status-failed',
        message: 'The revocation was rejected. Check the connection again before trying to revoke it.',
      };
    default:
      return { kind: 'unconfirmed', command };
  }
}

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
  const checkedConnection =
    state.kind === 'checked' ||
    state.kind === 'confirming' ||
    state.kind === 'revoking' ||
    state.kind === 'unconfirmed';
  const busy =
    state.kind === 'signing-out' ||
    state.kind === 'enrolling' ||
    state.kind === 'loading' ||
    state.kind === 'checking' ||
    state.kind === 'revoking';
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
    kind: 'loading' | 'enrolling' | 'checking' | 'revoking',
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
    if (state.kind === 'checking' || state.kind === 'revoking') current.current?.abort();
    if (checkedConnection || state.kind === 'checking' || state.kind === 'status-failed') {
      setState({ kind: 'idle' });
    }
  };

  const reviewRevocation = () => {
    if (state.kind === 'checked' && state.status.lifecycle !== 'Revoked') {
      setState({ kind: 'confirming', status: state.status });
    }
  };

  const cancelRevocation = () => {
    if (state.kind === 'confirming') setState({ kind: 'checked', status: state.status });
  };

  const revoke = () => {
    let command: Revocation;
    if (state.kind === 'unconfirmed') {
      command = state.command;
    } else if (state.kind === 'confirming' && state.status.lifecycle !== 'Revoked') {
      if (typeof globalThis.crypto?.randomUUID !== 'function') {
        setState({
          kind: 'status-failed',
          message: 'Revocation requires a secure browser connection. Check the connection again over HTTPS.',
        });
        return;
      }
      command = { parentNodeId, connectionId, expectedRevision: state.status.revision, commandId: crypto.randomUUID() };
    } else {
      return;
    }
    return run(
      'revoking',
      async (signal) => ({ kind: 'checked', status: await revokeConnection(command, signal) }),
      (error) => revocationFailed(error, command),
    );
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
    reviewRevocation,
    cancelRevocation,
    revoke,
    reference,
    invalidReference: !!reference && !secretRef,
    signedOut,
    canSwitchAccount: checkedConnection || state.kind === 'loaded' || state.kind === 'enrolled',
    canLookup,
    canEnroll,
    clear,
    lookup,
    editReference,
    enroll,
    logout,
  };
}
