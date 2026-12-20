import { Code, ConnectError } from '@connectrpc/connect';
import { useCallback, useEffect, useRef, useState } from 'react';
import { flushSync } from 'react-dom';

import { parseSecretRefId, type SecretRefId } from '@/features/secrets/domain/secret-ref';

import {
  type Activation,
  type ConnectionStatus,
  type CredentialDirectory,
  type ProviderScope,
  type Registration,
  type RegistrationReceipt,
  type Revocation,
  type SessionAnswer,
  type SessionRequest,
  type Validation,
  type ValidationReceipt,
  activateConnection,
  bedrock,
  enrollReference,
  invalidConnectionToken,
  listReferences,
  readConnectionStatus,
  registerConnection,
  revokeConnection,
  runSessionTurn,
  sessionRequest,
  signOut,
  validDatedModel,
  validPrompt,
  validateConnection,
} from './directory';
import { returnedAccountSlot } from './personal-account';

type UnconfirmedStep =
  | { kind: 'validation-unconfirmed'; command: Validation }
  | { kind: 'activation-unconfirmed'; command: Activation };

type Operation =
  | 'loading'
  | 'enrolling'
  | 'checking'
  | 'registering'
  | 'revoking'
  | 'validating'
  | 'activating'
  | 'sending';

type State =
  | { kind: 'personal' | 'idle' | 'enrolled' | 'signing-out' | 'signed-out' | Operation }
  | { kind: 'sign-in'; personal?: true }
  | UnconfirmedStep
  | { kind: 'validated'; receipt: ValidationReceipt }
  | { kind: 'activated'; revision: bigint }
  | { kind: 'failed' | 'enrollment-failed' | 'status-failed'; message: string }
  | { kind: 'checked'; status: ConnectionStatus; answer?: SessionAnswer }
  | { kind: 'confirming'; status: ConnectionStatus }
  | { kind: 'unconfirmed'; command: Revocation }
  | (CredentialDirectory & { kind: 'loaded'; selected?: SecretRefId; servedModel: string; notice?: string })
  | { kind: 'registration-unconfirmed'; command: Registration }
  | { kind: 'registered'; receipt: RegistrationReceipt };

function stepFailed(error: unknown, retry: UnconfirmedStep): State {
  const action = retry.kind === 'validation-unconfirmed' ? 'validate' : 'activate';
  switch (ConnectError.from(error).code) {
    case Code.Unauthenticated:
      return { kind: 'sign-in' };
    case Code.PermissionDenied:
      return {
        kind: 'status-failed',
        message: `You need permission to ${action} this connection. Check the connection again after requesting access.`,
      };
    case Code.Aborted:
    case Code.AlreadyExists:
    case Code.InvalidArgument:
    case Code.NotFound:
    case Code.FailedPrecondition:
    case Code.OutOfRange:
      return {
        kind: 'status-failed',
        message:
          action === 'validate'
            ? 'Validation was rejected. Check the connection again before validating.'
            : 'Activation was rejected. The receipt may have expired. Check the connection again before validating.',
      };
    default:
      return retry;
  }
}

function registrationFailed(error: unknown, command: Registration): State {
  switch (ConnectError.from(error).code) {
    case Code.Unauthenticated:
      return { kind: 'sign-in' };
    case Code.PermissionDenied:
      return {
        kind: 'status-failed',
        message:
          'You need permission to register a connection for this project. Find credentials again after requesting access.',
      };
    case Code.Aborted:
    case Code.AlreadyExists:
      return {
        kind: 'status-failed',
        message: 'The connection already exists or has changed. Check the connection for its current status.',
      };
    case Code.InvalidArgument:
    case Code.NotFound:
    case Code.FailedPrecondition:
    case Code.OutOfRange:
      return { kind: 'status-failed', message: 'Check the approved model and project, then find credentials again.' };
    default:
      return { kind: 'registration-unconfirmed', command };
  }
}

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

export function sessionFailed(error: unknown): { kind: 'sign-in' } | { kind: 'status-failed'; message: string } {
  switch (ConnectError.from(error).code) {
    case Code.Unauthenticated:
      return { kind: 'sign-in' };
    case Code.PermissionDenied:
      return { kind: 'status-failed', message: 'You need separate permission to send a prompt to this Session.' };
    case Code.NotFound:
    case Code.FailedPrecondition:
    case Code.Aborted:
      return {
        kind: 'status-failed',
        message: 'This connection or its Session is unavailable. Check the connection and Session readiness.',
      };
    case Code.InvalidArgument:
      return {
        kind: 'status-failed',
        message: 'The prompt was rejected. Check the connection before sending a new prompt.',
      };
    default:
      return {
        kind: 'status-failed',
        message: 'No answer could be confirmed. The provider may have charged for this prompt. It was not resent.',
      };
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

// Console sign-in always returns to /provider-settings. Carry only the view across that round trip.
const returnView = 'trogonai.provider-settings.return-view';

function initialView(): State {
  if (window.location.search === '?view=personal' || returnedAccountSlot()) return { kind: 'personal' };
  try {
    if (!window.location.search && sessionStorage.getItem(returnView) === 'personal') return { kind: 'personal' };
  } catch {
    // Storage may be unavailable in a restricted browser.
  }
  return { kind: 'idle' };
}

function rememberView(personal: boolean) {
  try {
    if (personal) sessionStorage.setItem(returnView, 'personal');
    else sessionStorage.removeItem(returnView);
  } catch {
    // Sign-in also works when the user has to reopen personal accounts manually.
  }
}

export function useDirectory(sessionTag?: string) {
  const [provider, setProvider] = useState<ProviderScope>(bedrock);
  const [project, setProject] = useState('');
  const [reference, setReference] = useState('');
  const [connectionId, setConnectionId] = useState('');
  const [state, setState] = useState<State>(initialView);
  const awaitingConsent = useRef(false);
  const current = useRef<AbortController | null>(null);
  const channel = useRef<BroadcastChannel | null>(null);
  const parentNodeId = project.trim();
  const invalidProject = new TextEncoder().encode(parentNodeId).length > 256 || /\p{Cs}/u.test(parentNodeId);
  const invalidConnection = invalidConnectionToken(connectionId);
  const isBedrock = provider.providerId === 'bedrock';
  const selectedOption =
    state.kind === 'loaded' && isBedrock
      ? state.options.find((option) => option.secretRef === state.selected)
      : undefined;
  const secretRef = isBedrock ? selectedOption?.secretRef : parseSecretRefId(reference);
  const signedOut = state.kind === 'sign-in' || state.kind === 'signed-out';
  const checkedConnection =
    state.kind === 'checked' ||
    state.kind === 'sending' ||
    state.kind === 'validating' ||
    state.kind === 'validation-unconfirmed' ||
    state.kind === 'validated' ||
    state.kind === 'activating' ||
    state.kind === 'activation-unconfirmed' ||
    state.kind === 'activated' ||
    state.kind === 'confirming' ||
    state.kind === 'revoking' ||
    state.kind === 'unconfirmed';
  const registration =
    state.kind === 'registering' || state.kind === 'registration-unconfirmed' || state.kind === 'registered';
  const connectionBusy =
    state.kind === 'checking' ||
    state.kind === 'sending' ||
    state.kind === 'registering' ||
    state.kind === 'revoking' ||
    state.kind === 'validating' ||
    state.kind === 'activating';
  const busy = connectionBusy || state.kind === 'signing-out' || state.kind === 'enrolling' || state.kind === 'loading';
  const canLookup = !!parentNodeId && !invalidProject && !busy;
  const canEnroll =
    canLookup &&
    !signedOut &&
    !!secretRef &&
    (!isBedrock || (state.kind === 'loaded' && !state.references.includes(secretRef)));
  const canCheck = canLookup && !signedOut && !!connectionId && !invalidConnection;
  const validModel =
    state.kind === 'loaded' &&
    (isBedrock
      ? selectedOption?.connectionId === connectionId && selectedOption.servedModel === state.servedModel
      : validDatedModel(state.servedModel));
  const canRegister = canCheck && validModel && !!state.selected && state.references.includes(state.selected);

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
    rememberView(false);
    // Remove references before the browser freezes a page for back/forward navigation.
    const hide = () => flushSync(() => clear());
    const restore = (event: PageTransitionEvent) => {
      if (event.persisted) hide();
    };
    const onVisibility = () => {
      // A provider opens in a separate tab. Only its waiting screen may survive the tab switch.
      if (document.hidden && !awaitingConsent.current) hide();
    };
    window.addEventListener('pagehide', hide);
    window.addEventListener('pageshow', restore);
    document.addEventListener('visibilitychange', onVisibility);

    // A login callback can replace the HttpOnly session in a different tab.
    if (typeof BroadcastChannel !== 'undefined') {
      channel.current = new BroadcastChannel('trogonai-provider-settings');
      channel.current.onmessage = (message) => {
        if (message?.data === 'provider-returned' && awaitingConsent.current) return;
        clear();
      };
      channel.current.postMessage(returnedAccountSlot() ? 'provider-returned' : 'invalidate');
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
    kind: Operation,
    operation: (request: SessionRequest) => Promise<State>,
    failure: (error: unknown) => State,
  ) => {
    current.current?.abort();
    const request = new AbortController();
    current.current = request;
    setState({ kind });
    let next: State;
    try {
      next = await operation(sessionRequest(request.signal, sessionTag));
    } catch (error) {
      next = failure(error);
    }
    if (request.signal.aborted) return;
    if (next.kind === 'sign-in' || (isBedrock && kind === 'enrolling' && (next.kind !== 'loaded' || !next.selected))) {
      setConnectionId('');
    }
    if (next.kind === 'sign-in' || next.kind === 'enrolled') setReference('');
    setState(next);
  };

  const openPersonal = () => {
    if (busy || signedOut) return;
    clear();
    setState({ kind: 'personal' });
  };

  const requireSignIn = useCallback(() => {
    clear();
    setState({ kind: 'sign-in', personal: true });
  }, [clear]);

  const startSignIn = () => {
    rememberView(state.kind === 'personal' || (state.kind === 'sign-in' && !!state.personal));
    clear();
  };

  const switchProvider = (next: ProviderScope) => {
    clear(project);
    setProvider(next);
  };

  const lookup = () => {
    if (!canLookup) return;
    if (isBedrock) setConnectionId('');
    return run(
      'loading',
      async (request) => ({
        kind: 'loaded',
        ...(await listReferences(parentNodeId, provider, request)),
        servedModel: '',
      }),
      failed,
    );
  };

  const editConnection = (value: string) => {
    setConnectionId(value);
    if (connectionBusy) current.current?.abort();
    if (isBedrock && state.kind === 'loaded') {
      setState({ ...state, selected: undefined, servedModel: '', notice: undefined });
    }
    if (checkedConnection || registration || state.kind === 'checking' || state.kind === 'status-failed') {
      setState({ kind: 'idle' });
    }
  };

  const selectCredential = (selected: SecretRefId) => {
    if (state.kind !== 'loaded') return;
    if (isBedrock) {
      const option = state.options.find((item) => item.secretRef === selected);
      if (!option) return;
      setConnectionId(option.connectionId);
      setState({ ...state, selected, servedModel: option.servedModel, notice: undefined });
    } else if (state.references.includes(selected)) {
      setState({ ...state, selected });
    }
  };

  const editModel = (servedModel: string) => {
    setState((previous) => (previous.kind === 'loaded' ? { ...previous, servedModel } : previous));
  };

  const newCommandId = () => {
    if (typeof globalThis.crypto?.randomUUID === 'function') return crypto.randomUUID();
    setState({
      kind: 'status-failed',
      message: 'This action requires a secure browser connection. Open this page over HTTPS and try again.',
    });
    return undefined;
  };

  const register = () => {
    let command: Registration;
    if (state.kind === 'registration-unconfirmed') {
      command = state.command;
    } else if (state.kind === 'loaded' && canRegister && state.selected) {
      const commandId = newCommandId();
      if (!commandId) return;
      command = {
        parentNodeId,
        connectionId,
        secretRef: state.selected,
        servedModel: state.servedModel,
        commandId,
      };
    } else {
      return;
    }
    return run(
      'registering',
      async (request) => ({ kind: 'registered', receipt: await registerConnection(command, request) }),
      (error) => registrationFailed(error, command),
    );
  };

  const sendPrompt = (prompt: string) => {
    if (state.kind !== 'checked' || state.status.lifecycle !== 'Active' || state.answer || !validPrompt(prompt)) return;
    const turnId = newCommandId();
    if (!turnId) return;
    const { status } = state;
    const turn = { parentNodeId, connectionId, expectedRevision: status.revision, turnId, prompt };
    return run(
      'sending',
      async (request) => ({ kind: 'checked', status, answer: await runSessionTurn(turn, request) }),
      sessionFailed,
    );
  };

  const validate = () => {
    let command: Validation;
    if (state.kind === 'validation-unconfirmed') {
      command = state.command;
    } else if (state.kind === 'checked' && state.status.lifecycle === 'Pending') {
      const commandId = newCommandId();
      if (!commandId) return;
      command = { parentNodeId, connectionId, expectedRevision: state.status.revision, commandId };
    } else {
      return;
    }
    return run(
      'validating',
      async (request) => ({ kind: 'validated', receipt: await validateConnection(command, request) }),
      (error) => stepFailed(error, { kind: 'validation-unconfirmed', command }),
    );
  };

  const activate = () => {
    let command: Activation;
    if (state.kind === 'activation-unconfirmed') {
      command = state.command;
    } else if (state.kind === 'validated') {
      const commandId = newCommandId();
      if (!commandId) return;
      command = { ...state.receipt, commandId };
    } else {
      return;
    }
    return run(
      'activating',
      async (request) => ({ kind: 'activated', revision: await activateConnection(command, request) }),
      (error) => stepFailed(error, { kind: 'activation-unconfirmed', command }),
    );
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
      const commandId = newCommandId();
      if (!commandId) return;
      command = { parentNodeId, connectionId, expectedRevision: state.status.revision, commandId };
    } else {
      return;
    }
    return run(
      'revoking',
      async (request) => ({ kind: 'checked', status: await revokeConnection(command, request) }),
      (error) => revocationFailed(error, command),
    );
  };

  const check = () => {
    if (!canCheck) return;
    return run(
      'checking',
      async (request) => ({ kind: 'checked', status: await readConnectionStatus(parentNodeId, connectionId, request) }),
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
      async (request) => {
        try {
          await enrollReference(parentNodeId, secretRef, request);
        } catch (error) {
          // A lost response can follow a committed enrollment. Reconcile with a read, never a second write.
          const code = ConnectError.from(error).code;
          if (
            !selectedOption ||
            ![Code.Unknown, Code.Unavailable, Code.DeadlineExceeded, Code.AlreadyExists].includes(code)
          ) {
            return enrollmentFailed(error);
          }
        }
        if (!selectedOption) return { kind: 'enrolled' };
        request.signal.throwIfAborted();
        let entries: CredentialDirectory;
        try {
          entries = await listReferences(parentNodeId, provider, request);
        } catch (error) {
          return failed(error);
        }
        const eligible =
          entries.references.includes(secretRef) &&
          entries.options.some(
            (option) =>
              option.secretRef === secretRef &&
              option.connectionId === selectedOption.connectionId &&
              option.servedModel === selectedOption.servedModel &&
              option.displayName === selectedOption.displayName,
          );
        if (!eligible) {
          return {
            kind: 'loaded',
            ...entries,
            servedModel: '',
            notice: 'Enrollment could not be confirmed. Review the latest credentials before continuing.',
          };
        }
        return {
          kind: 'loaded',
          ...entries,
          selected: secretRef,
          servedModel: selectedOption.servedModel,
          notice: 'Credential enrolled. You can now register the connection.',
        };
      },
      enrollmentFailed,
    );
  };

  const leaveSession = () => {
    clear();
    channel.current?.postMessage('invalidate');
  };

  const logout = async () => {
    leaveSession();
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
    provider,
    switchProvider,
    selectedOption,
    project,
    invalidProject,
    connectionId,
    invalidConnection,
    canCheck,
    editConnection,
    canRegister,
    validModel,
    selectCredential,
    editModel,
    register,
    validate,
    activate,
    sendPrompt,
    check,
    reviewRevocation,
    cancelRevocation,
    revoke,
    reference,
    invalidReference: !!reference && !secretRef,
    signedOut,
    openPersonal,
    awaitingConsent,
    requireSignIn,
    startSignIn,
    busy,
    canSwitchAccount:
      state.kind === 'personal' ||
      checkedConnection ||
      registration ||
      state.kind === 'loaded' ||
      state.kind === 'enrolled',
    canLookup,
    canEnroll,
    clear,
    lookup,
    editReference,
    enroll,
    leaveSession,
    logout,
  };
}
