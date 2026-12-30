import { Code, ConnectError } from '@connectrpc/connect';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { ArchiveIcon, MessagesSquareIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import {
  CHANNEL_HISTORY_LIMIT,
  CHANNEL_LIST_LIMIT,
  CHANNEL_READ_LIMIT,
  channelClient,
  hasControlChar,
  MAX_CHANNEL_TEXT_BYTES,
  textByteLength,
  type ChannelClient,
  type ChannelSnapshot,
  type ChannelSummary,
} from './channel-client';
import { MemberChannelFlow } from './member-channel-flow';
import { MemberFlowDetail } from './member-flow-detail';
import { useTeamMutation } from './use-team-mutation';

/** Domain `ChannelState::validate_references` mention cardinality. */
const MAX_CHANNEL_MENTIONS = 128;
/** Domain `ChannelPrincipal` max length. */
const MAX_CHANNEL_PRINCIPAL_BYTES = 1024;
const CHANNEL_PAGE_SIZE = 12;

function channelKey(tag: string, project: string, teamId: string, channelId: string) {
  return ['team-channel', tag, project, teamId, channelId] as const;
}

function channelListKey(tag: string, project: string, teamId: string) {
  return ['team-channel-list', tag, project, teamId] as const;
}

/** Parse human-authored `agent:` / `person:` targets; `undefined` when outside domain limits. */
function parseMentions(draft: string): string[] | undefined {
  const parts = draft
    .split(/[\s,]+/)
    .map((part) => part.trim())
    .filter(Boolean);
  if (parts.length > MAX_CHANNEL_MENTIONS) return undefined;
  const seen = new Set<string>();
  for (const part of parts) {
    const target = part.startsWith('agent:')
      ? part.slice('agent:'.length)
      : part.startsWith('person:')
        ? part.slice('person:'.length)
        : undefined;
    if (!target || textByteLength(part) > MAX_CHANNEL_PRINCIPAL_BYTES || hasControlChar(part) || seen.has(part)) {
      return undefined;
    }
    seen.add(part);
  }
  return parts;
}

function failure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to this channel.';
    case Code.NotFound:
      return 'No channel found. Create it or check the channel ID.';
    case Code.InvalidArgument:
      return 'Check the channel ID and message text.';
    case Code.ResourceExhausted:
      return 'This change needs more history space. Read the remaining pages before trying a final mark as read. If that fails, you can still try to leave.';
    case Code.FailedPrecondition:
    case Code.Aborted:
      return 'This channel changed. Refresh and try again.';
    case Code.AlreadyExists:
      return 'That channel already exists.';
    case Code.DataLoss:
      return 'The channel response could not be verified.';
    default:
      return 'The channel is unavailable. Try again.';
  }
}

function lastDisplayedRevision(snapshot: ChannelSnapshot) {
  let latest: bigint | undefined;
  for (const post of snapshot.posts) {
    if (latest === undefined || post.revision > latest) latest = post.revision;
  }
  return latest;
}

export function TeamChannelPanel(props: Parameters<typeof ChannelView>[0]) {
  return <ChannelView key={JSON.stringify([props.tag, props.project, props.teamId])} {...props} />;
}

function ChannelView({
  project,
  teamId,
  tag,
  onUnauthenticated,
  client,
}: {
  project: string;
  teamId: string;
  tag: string;
  onUnauthenticated: () => void;
  client?: ChannelClient;
}) {
  const queries = useQueryClient();
  const posts = useRef<HTMLUListElement>(null);
  const transport = useMemo(() => client ?? channelClient(tag), [client, tag]);
  const [draftId, setDraftId] = useState('');
  const [successorDraft, setSuccessorDraft] = useState('');
  const [choosingSuccessor, setChoosingSuccessor] = useState(false);
  const [channelId, setChannelId] = useState('');
  const [expired, setExpired] = useState(false);
  const [denied, setDenied] = useState(false);
  const [reviewing, setReviewing] = useState(false);
  const [reply, setReply] = useState<{ id: string; sender: string }>();
  const [compose, setCompose] = useState('');
  const [mentions, setMentions] = useState('');
  const [pending, setPending] = useState<{ requestId: string; expectedRevision: bigint }>();
  /** Client-only exclusive continuation; never written to the durable reader cursor. */
  const [afterRevision, setAfterRevision] = useState<bigint>();
  const key = useMemo(() => channelKey(tag, project, teamId, channelId), [tag, project, teamId, channelId]);
  const listKey = useMemo(() => channelListKey(tag, project, teamId), [tag, project, teamId]);
  const active = !!channelId && !expired && !denied;
  const listing = !expired && !denied;

  const clearCompose = () => {
    setReply(undefined);
    setCompose('');
    setMentions('');
    setPending(undefined);
  };

  const successor = useTeamMutation({
    mutationFn: async (input: { id: string; sourceRevision: bigint }) => {
      const created = await transport.createChannel({ project, teamId, channelId: input.id });
      return { ...input, revision: created.revision };
    },
    onSuccess: () => void queries.invalidateQueries({ queryKey: listKey }),
  });

  const prepareRotation = useTeamMutation({
    mutationFn: async (input: { id: string; sourceRevision: bigint }) => {
      const target = await transport.prepareChannelRotation({
        project,
        teamId,
        channelId,
        expectedRevision: input.sourceRevision,
        successorChannelId: input.id,
      });
      return { ...input, revision: target.successorRevision };
    },
  });

  const clearPrivateState = () => {
    // Detach the observer so a late prepare receipt cannot authorize another selection.
    prepareRotation.reset();
    successor.reset();
    setChoosingSuccessor(false);
    setSuccessorDraft('');
    clearCompose();
    setAfterRevision(undefined);
  };

  const clearChannelQueries = () => {
    queries.removeQueries({ queryKey: key });
    queries.removeQueries({ queryKey: listKey });
  };

  const query = useQuery({
    queryKey: [...key, afterRevision?.toString()],
    queryFn: ({ signal }) =>
      transport.readChannel({
        project,
        teamId,
        channelId,
        limit: CHANNEL_READ_LIMIT,
        signal,
        ...(afterRevision !== undefined ? { afterRevision } : {}),
      }),
    enabled: active,
    retry: false,
    refetchOnWindowFocus: true,
    refetchInterval: (query) => (query.state.error ? false : 5000),
    refetchIntervalInBackground: false,
    gcTime: 0,
    networkMode: 'always',
  });

  const list = useQuery({
    queryKey: listKey,
    queryFn: ({ signal }) => transport.listChannels({ project, teamId, signal }),
    enabled: listing,
    retry: false,
    refetchOnWindowFocus: true,
    refetchInterval: (current) => (current.state.error ? false : 30000),
    refetchIntervalInBackground: false,
    gcTime: 0,
    networkMode: 'always',
  });

  const queryFailure = query.error ?? query.failureReason;
  const listFailure = list.error ?? list.failureReason;
  const channelError = denied ? Code.PermissionDenied : queryFailure && ConnectError.from(queryFailure).code;
  const listError = denied ? Code.PermissionDenied : listFailure && ConnectError.from(listFailure).code;
  const authError =
    channelError === Code.Unauthenticated || listError === Code.Unauthenticated
      ? Code.Unauthenticated
      : channelError === Code.PermissionDenied || listError === Code.PermissionDenied
        ? Code.PermissionDenied
        : undefined;

  useEffect(() => {
    if (authError === Code.Unauthenticated) {
      clearPrivateState();
      setExpired(true);
      clearChannelQueries();
      onUnauthenticated();
      return;
    }
    if (authError === Code.PermissionDenied && (queryFailure || listFailure)) {
      clearPrivateState();
      setDenied(true);
      clearChannelQueries();
    }
  }, [authError, onUnauthenticated, queries, key, listKey, queryFailure, listFailure]);

  useEffect(() => {
    return () => {
      if (!channelId) return;
      queries.removeQueries({ queryKey: key });
    };
  }, [key, channelId, queries]);

  useEffect(() => {
    return () => {
      queries.removeQueries({ queryKey: listKey });
    };
  }, [listKey, queries]);

  useEffect(() => {
    const page = query.data;
    if (!page) return;
    if (!page.joined) {
      clearPrivateState();
      return;
    }
    if (afterRevision !== undefined && page.cursor >= afterRevision) {
      setAfterRevision(undefined);
    }
    if (reply && !page.posts.some((post) => post.messageId === reply.id)) {
      setReply(undefined);
      setPending(undefined);
    }
  }, [query.data, afterRevision, reply]);

  const onAuthFailure = (code: Code) => {
    if (code === Code.Unauthenticated) {
      clearPrivateState();
      setExpired(true);
      clearChannelQueries();
      onUnauthenticated();
      return true;
    }
    if (code === Code.PermissionDenied) {
      clearPrivateState();
      setDenied(true);
      clearChannelQueries();
      return true;
    }
    return false;
  };

  const resetCommands = () => {
    create.reset();
    join.reset();
    leave.reset();
    archive.reset();
    rotate.reset();
    post.reset();
    markRead.reset();
  };

  const refresh = () => {
    resetCommands();
    setReviewing(true);
    setDenied(false);
    void Promise.all([
      list.refetch().then((result) => {
        if (result.error) onAuthFailure(ConnectError.from(result.error).code);
      }),
      channelId
        ? query.refetch().then((result) => {
            if (result.error) onAuthFailure(ConnectError.from(result.error).code);
          })
        : Promise.resolve(),
    ]).finally(() => setReviewing(false));
  };

  const selectChannel = (next: string) => {
    resetCommands();
    clearPrivateState();
    setDenied(false);
    setExpired(false);
    setDraftId(next);
    if (channelId === next) refresh();
    else setChannelId(next);
  };

  const create = useTeamMutation({
    mutationFn: (nextChannelId: string) => transport.createChannel({ project, teamId, channelId: nextChannelId }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: async (_result, nextChannelId) => {
      clearPrivateState();
      setChannelId(nextChannelId);
      setDraftId(nextChannelId);
      setDenied(false);
      await queries.invalidateQueries({ queryKey: channelKey(tag, project, teamId, nextChannelId) });
      await queries.invalidateQueries({ queryKey: listKey });
    },
  });

  const join = useTeamMutation({
    mutationFn: (expectedRevision: bigint) => transport.joinChannel({ project, teamId, channelId, expectedRevision }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      setAfterRevision(undefined);
      void queries.invalidateQueries({ queryKey: key });
      void queries.invalidateQueries({ queryKey: listKey });
    },
  });

  const leave = useTeamMutation({
    mutationFn: (expectedRevision: bigint) => transport.leaveChannel({ project, teamId, channelId, expectedRevision }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: ({ revision }) => {
      clearPrivateState();
      queries.removeQueries({ queryKey: key });
      // A slow directory refresh must not keep showing the former membership's count.
      queries.setQueryData<ChannelSummary[]>(listKey, (rows) =>
        rows?.map((row) =>
          row.channelId === channelId && row.revision <= revision
            ? { channelId, revision, joined: false, archived: row.archived }
            : row,
        ),
      );
      void query.refetch();
      void queries.invalidateQueries({ queryKey: listKey });
    },
  });

  const archive = useTeamMutation({
    mutationFn: (expectedRevision: bigint) =>
      transport.archiveChannel({ project, teamId, channelId, expectedRevision }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      void queries.invalidateQueries({ queryKey: key });
      void queries.invalidateQueries({ queryKey: listKey });
    },
  });

  const rotate = useTeamMutation({
    mutationFn: (input: { expectedRevision: bigint; successorChannelId: string; successorRevision: bigint }) =>
      transport.rotateChannel({
        project,
        teamId,
        channelId,
        expectedRevision: input.expectedRevision,
        successorChannelId: input.successorChannelId,
        successorRevision: input.successorRevision,
      }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      prepareRotation.reset();
      successor.reset();
      setSuccessorDraft('');
      void queries.invalidateQueries({ queryKey: key });
      void queries.invalidateQueries({ queryKey: listKey });
    },
  });

  const post = useTeamMutation({
    mutationFn: ({
      expectedRevision,
      requestId,
      text,
      mentions: nextMentions,
    }: {
      expectedRevision: bigint;
      requestId: string;
      text: string;
      mentions?: string[];
    }) =>
      transport.postToChannel({
        project,
        teamId,
        channelId,
        expectedRevision,
        requestId,
        text,
        replyTo: reply?.id,
        mentions: nextMentions,
      }),
    onError: (err) => {
      if (ConnectError.from(err).code === Code.Aborted) setPending(undefined);
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      clearCompose();
      setAfterRevision(undefined);
      void queries.invalidateQueries({ queryKey: key });
      void queries.invalidateQueries({ queryKey: listKey });
    },
  });

  const markRead = useTeamMutation({
    mutationFn: ({ expectedRevision, cursor }: { expectedRevision: bigint; cursor: bigint }) =>
      transport.advanceReaderCursor({ project, teamId, channelId, expectedRevision, cursor }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      setAfterRevision(undefined);
      void queries.invalidateQueries({ queryKey: key });
      void queries.invalidateQueries({ queryKey: listKey });
    },
  });

  if (expired || authError === Code.Unauthenticated) return null;

  const snapshot = authError || channelError || reviewing || !channelId || leave.isPending ? undefined : query.data;
  const channels = authError || listError || reviewing ? undefined : list.data;
  const loading = active && (query.isPending || reviewing || leave.isPending);
  const listLoading = listing && (list.isPending || reviewing);
  const composeBytes = textByteLength(compose);
  const parsedMentions = parseMentions(mentions);
  const composeValid =
    compose.trim().length > 0 && composeBytes <= MAX_CHANNEL_TEXT_BYTES && parsedMentions !== undefined;
  const displayed = snapshot ? lastDisplayedRevision(snapshot) : undefined;
  const markable = displayed ?? afterRevision;
  const canMarkRead =
    !!snapshot?.joined && markable !== undefined && markable > snapshot.cursor && markable <= snapshot.revision;
  const canContinue = !!snapshot?.joined && displayed !== undefined && displayed < snapshot.revision;
  const continuing = afterRevision !== undefined;
  const recovering = snapshot?.recoveryAvailable === true;
  // Exactly 4096 without the recovery flag stays the older host's read-only ceiling.
  const legacyCeiling = snapshot?.revision === CHANNEL_HISTORY_LIMIT && !recovering;
  const full = legacyCeiling || recovering || snapshot?.postCapacity === 'exhausted';
  // Recovery only exposes a final mark after paging (empty continuation may keep afterRevision).
  const showMarkRead = !legacyCeiling && canMarkRead && markable !== undefined && (!recovering || !canContinue);
  // A retry can retrieve the receipt of the last accepted post.
  const postsBlocked = full && !pending;
  const busy =
    create.isPending ||
    join.isPending ||
    leave.isPending ||
    archive.isPending ||
    rotate.isPending ||
    post.isPending ||
    markRead.isPending ||
    query.isFetching ||
    reviewing;

  const nextId = successorDraft.trim();
  const occupied = channels?.some((row) => row.channelId === nextId);
  const preparing = prepareRotation.isPending || successor.isPending;
  const canCreateSuccessor =
    !!channels &&
    channels.length < CHANNEL_LIST_LIMIT &&
    !busy &&
    !preparing &&
    !list.isFetching &&
    !occupied &&
    !!nextId &&
    nextId !== channelId &&
    !hasControlChar(nextId) &&
    textByteLength(nextId) <= 128 &&
    !successor.isError;
  const rotation = prepareRotation.data ?? successor.data;
  const showRotation = choosingSuccessor || full || snapshot?.postCapacity === 'low' || preparing || !!rotation;
  const successorRow = rotation && channels?.find((row) => row.channelId === rotation.id);
  const successorGone = !!prepareRotation.data && !!channels && !successorRow;
  const successorArchived = !!successorRow?.archived;
  const successorMoved = !!rotation && !!successorRow && successorRow.revision > rotation.revision;
  const sourceMoved = !!rotation && !!snapshot && rotation.sourceRevision !== snapshot.revision;
  const candidates =
    channels?.filter((row) => row.channelId !== channelId && !row.archived && row.channelId.startsWith(nextId)) ?? [];
  const canConfirmRotation =
    !!rotation &&
    !!snapshot &&
    !!channels &&
    !busy &&
    !list.isFetching &&
    !successorGone &&
    !successorArchived &&
    !successorMoved &&
    !sourceMoved &&
    !rotate.isError &&
    !rotate.isSuccess;

  const commandError =
    create.error ||
    join.error ||
    leave.error ||
    archive.error ||
    rotate.error ||
    post.error ||
    markRead.error ||
    queryFailure;
  const commandCode = denied
    ? Code.PermissionDenied
    : commandError && !reviewing
      ? ConnectError.from(commandError).code
      : undefined;

  return (
    <Card>
      <CardHeader className="flex-wrap">
        <CardTitle className="flex items-center gap-2">
          <MessagesSquareIcon aria-hidden className="text-primary-ink size-4" /> Team channel
          {snapshot && <Badge variant="secondary">rev {snapshot.revision.toString()}</Badge>}
          {snapshot?.joined && <Badge variant="secondary">Joined</Badge>}
          {snapshot?.archived && <Badge variant="secondary">Archived</Badge>}
        </CardTitle>
        <Button type="button" variant="outline" size="sm" disabled={busy} onClick={refresh}>
          <RefreshCwIcon aria-hidden /> Refresh channel
        </Button>
      </CardHeader>
      <div className="grid gap-4 p-4">
        <div aria-live="polite" className="grid gap-2">
          {authError ? null : listError ? (
            <p role="alert" className="text-danger-ink">
              Channel discovery is unavailable. Enter a channel ID to read it directly.
            </p>
          ) : listLoading && !channels ? (
            <p role="status">Loading channels…</p>
          ) : channels?.length ? (
            <ChannelDirectory channels={channels} channelId={channelId} busy={busy} selectChannel={selectChannel} />
          ) : (
            <p className="text-muted-foreground text-sm">No channels discovered for this team yet.</p>
          )}
        </div>

        <form
          className="flex flex-wrap items-end gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            const next = draftId.trim();
            if (!next) return;
            selectChannel(next);
          }}
        >
          <label className="grid min-w-[12rem] flex-1 gap-2 text-sm">
            Channel ID
            <Input
              value={draftId}
              onChange={(event) => setDraftId(event.target.value)}
              autoComplete="off"
              spellCheck={false}
              disabled={busy}
            />
          </label>
          <Button type="submit" disabled={!draftId.trim() || busy}>
            Read channel
          </Button>
          <Button
            type="button"
            variant="outline"
            disabled={!draftId.trim() || busy || preparing}
            onClick={() => {
              const next = draftId.trim();
              if (!next) return;
              create.reset();
              create.mutate(next);
            }}
          >
            Create channel
          </Button>
        </form>

        <div aria-live="polite">
          {!channelId && commandCode && commandCode !== Code.NotFound ? (
            <p role="alert" className="text-danger-ink">
              {failure(commandCode)}
            </p>
          ) : !channelId ? (
            <p className="text-muted-foreground text-sm">
              Select a discovered channel or enter a channel ID to read membership and posts.
            </p>
          ) : loading ? (
            <p role="status">Loading channel…</p>
          ) : commandCode && commandCode !== Code.NotFound && !snapshot ? (
            <p role="alert" className="text-danger-ink">
              {failure(commandCode)}
            </p>
          ) : snapshot ? (
            <div className="grid gap-4">
              <dl className="bg-muted/40 grid gap-4 rounded-md border p-3 sm:grid-cols-3">
                <div className="flex flex-col gap-1">
                  <dt className="micro text-muted-foreground">Channel</dt>
                  <dd className="font-mono text-sm wrap-anywhere">
                    <bdi>{channelId}</bdi>
                  </dd>
                </div>
                <div className="flex flex-col gap-1">
                  <dt className="micro text-muted-foreground">Reader cursor</dt>
                  <dd className="font-mono text-sm">{snapshot.cursor.toString()}</dd>
                </div>
                <div className="flex flex-col gap-1">
                  <dt className="micro text-muted-foreground">Posts</dt>
                  <dd className="font-mono text-sm">{snapshot.posts.length}</dd>
                </div>
              </dl>

              {snapshot.postCapacity === 'low' ? (
                <p role="status" className="text-muted-foreground text-sm">
                  This channel has room for at most 16 more posts.
                </p>
              ) : null}
              {legacyCeiling ? (
                <p role="status" className="text-muted-foreground text-sm">
                  This channel has reached its 4,096-event limit. You can still read available pages. Continue in a
                  separate channel.
                </p>
              ) : recovering ? (
                <p role="status" className="text-muted-foreground text-sm">
                  This channel is full. No one can join or post here.
                  {snapshot.joined &&
                    ' To mark it as read, go to the last page first. If you leave, you cannot rejoin.'}
                </p>
              ) : snapshot.postCapacity === 'exhausted' ? (
                <p role="status" className="text-muted-foreground text-sm">
                  No new posts fit. Finish reading before you mark the last post as read or leave.
                </p>
              ) : null}

              {snapshot.successorChannelId ? (
                <section className="grid gap-2 rounded-md border p-3 text-sm" aria-label="Channel successor">
                  <p role="status" className="wrap-anywhere">
                    Discussion continues in <bdi>{snapshot.successorChannelId}</bdi>. Join separately after opening it.
                    Opening it clears your current draft.
                  </p>
                  <Button
                    size="sm"
                    className="justify-self-start"
                    disabled={busy}
                    onClick={() => selectChannel(snapshot.successorChannelId!)}
                  >
                    Open <bdi>{snapshot.successorChannelId}</bdi>
                  </Button>
                </section>
              ) : !snapshot.archived && !legacyCeiling && showRotation ? (
                <section className="grid gap-2 rounded-md border p-3 text-sm" aria-label="Channel rotation">
                  {rotation ? (
                    <>
                      <p role="status" className="wrap-anywhere">
                        Rotate <bdi>{channelId}</bdi> at rev {rotation.sourceRevision.toString()} into{' '}
                        <bdi>{rotation.id}</bdi> at rev {rotation.revision.toString()}. The host checks that the
                        successor was created later in this team.
                      </p>
                      {successorGone ? (
                        <p role="alert">The selected successor is no longer listed. Choose another open channel.</p>
                      ) : successorArchived ? (
                        <p role="alert">
                          The selected successor was archived. Keep this channel open and choose another.
                        </p>
                      ) : successorMoved ? (
                        <p role="alert">
                          The successor changed. Keep both open and select it again to review its revision.
                        </p>
                      ) : sourceMoved ? (
                        <p role="status">
                          Channel changed to revision {snapshot.revision.toString()}. Review the latest posts before
                          confirming.
                        </p>
                      ) : null}
                      {rotate.error ? (
                        <p role="alert">
                          Refresh to check whether rotation succeeded. Do not assume the source is archived yet.
                        </p>
                      ) : null}
                      <div className="flex flex-wrap gap-2">
                        <Button
                          size="sm"
                          variant="destructive"
                          disabled={!canConfirmRotation}
                          onClick={() =>
                            rotate.mutate({
                              expectedRevision: rotation.sourceRevision,
                              successorChannelId: rotation.id,
                              successorRevision: rotation.revision,
                            })
                          }
                        >
                          Confirm rotate at rev {rotation.sourceRevision.toString()}
                        </Button>
                        <Button
                          size="sm"
                          variant="outline"
                          disabled={busy}
                          onClick={() => {
                            rotate.reset();
                            prepareRotation.reset();
                            successor.reset();
                            setChoosingSuccessor(false);
                            setSuccessorDraft('');
                          }}
                        >
                          Keep both open
                        </Button>
                      </div>
                    </>
                  ) : (
                    <>
                      <label className="grid gap-2">
                        Successor channel ID
                        <Input
                          value={successorDraft}
                          spellCheck={false}
                          autoComplete="off"
                          disabled={busy || preparing}
                          onChange={(event) => {
                            setSuccessorDraft(event.target.value);
                            if (successor.isError) successor.reset();
                          }}
                        />
                      </label>
                      {!channels ? (
                        <p role="status">Refresh the channel list before creating a successor.</p>
                      ) : channels.length >= CHANNEL_LIST_LIMIT ? (
                        <p role="status">The channel directory is full.</p>
                      ) : occupied ||
                        (successor.error && ConnectError.from(successor.error).code === Code.AlreadyExists) ? (
                        <p role="status">That channel already exists. Select it below if eligible or enter a new ID.</p>
                      ) : successor.error ? (
                        <p role="alert">Creation could not be confirmed. Check the channel list before trying again.</p>
                      ) : (
                        <p>
                          Members join the new channel separately. Confirm rotation after creation to link the channels.
                        </p>
                      )}
                      <Button
                        size="sm"
                        className="justify-self-start"
                        disabled={!canCreateSuccessor}
                        onClick={() => {
                          rotate.reset();
                          prepareRotation.reset();
                          successor.mutate(
                            { id: nextId, sourceRevision: snapshot.revision },
                            {
                              onError: (error) => onAuthFailure(ConnectError.from(error).code),
                            },
                          );
                        }}
                      >
                        {successor.isPending ? 'Creating successor…' : 'Create successor'}
                      </Button>
                      {candidates.length > 0 ? (
                        <p>Or check whether an existing channel can receive new posts.</p>
                      ) : null}
                      {candidates.length > CHANNEL_PAGE_SIZE ? (
                        <p>
                          Showing the first {CHANNEL_PAGE_SIZE} matches. Enter a longer successor ID to narrow the list.
                        </p>
                      ) : null}
                      {prepareRotation.error ? (
                        <p role="alert">
                          {ConnectError.from(prepareRotation.error).code === Code.Aborted
                            ? 'Refresh the source and choose a later, open channel with room for posts.'
                            : 'Successor revision could not be confirmed. Refresh and try again.'}
                        </p>
                      ) : null}
                      <ul className="divide-y rounded-md border" aria-label="Successor candidates">
                        {candidates.slice(0, CHANNEL_PAGE_SIZE).map((row) => (
                          <li key={row.channelId} className="flex flex-wrap items-center gap-2 px-3 py-2">
                            <Button
                              type="button"
                              size="sm"
                              variant="outline"
                              disabled={busy || preparing || !channels || list.isFetching}
                              onClick={() => {
                                rotate.reset();
                                prepareRotation.reset();
                                prepareRotation.mutate(
                                  { id: row.channelId, sourceRevision: snapshot.revision },
                                  {
                                    onError: (error) => onAuthFailure(ConnectError.from(error).code),
                                  },
                                );
                              }}
                            >
                              Check <bdi className="font-mono wrap-anywhere">{row.channelId}</bdi>
                            </Button>
                            <Badge variant="secondary">rev {row.revision.toString()}</Badge>
                          </li>
                        ))}
                      </ul>
                    </>
                  )}
                </section>
              ) : null}

              <div className="flex flex-wrap gap-2">
                {!snapshot.archived && !legacyCeiling && !showRotation && (
                  <Button size="sm" variant="outline" disabled={busy} onClick={() => setChoosingSuccessor(true)}>
                    Choose successor
                  </Button>
                )}
                {!snapshot.archived && !legacyCeiling && !recovering && !snapshot.joined && (
                  <Button
                    size="sm"
                    disabled={busy || preparing}
                    onClick={() => {
                      join.reset();
                      join.mutate(snapshot.revision);
                    }}
                  >
                    Join
                  </Button>
                )}
                {snapshot.joined && !legacyCeiling && (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy || preparing}
                    onClick={() => {
                      leave.reset();
                      leave.mutate(snapshot.revision);
                    }}
                  >
                    Leave
                  </Button>
                )}
                {!snapshot.archived && !legacyCeiling && !rotation && !preparing && (
                  <Button
                    size="sm"
                    variant="destructive"
                    disabled={busy}
                    onClick={() => {
                      archive.reset();
                      archive.mutate(snapshot.revision);
                    }}
                  >
                    <ArchiveIcon aria-hidden /> Archive
                  </Button>
                )}
                {showMarkRead && markable !== undefined && (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy || preparing}
                    onClick={() => {
                      markRead.reset();
                      markRead.mutate({ expectedRevision: snapshot.revision, cursor: markable });
                    }}
                  >
                    Mark read through {markable.toString()}
                  </Button>
                )}
                {canContinue && displayed !== undefined && (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy}
                    onClick={() => {
                      resetCommands();
                      setReply(undefined);
                      setPending(undefined);
                      setAfterRevision(displayed);
                    }}
                  >
                    Next unread page
                  </Button>
                )}
                {continuing && (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy}
                    onClick={() => {
                      resetCommands();
                      setReply(undefined);
                      setPending(undefined);
                      setAfterRevision(undefined);
                    }}
                  >
                    First unread page
                  </Button>
                )}
              </div>

              {commandCode && (
                <p role="alert" className="text-danger-ink">
                  {failure(commandCode)}
                </p>
              )}

              <MemberFlowDetail>
                {(focus) => (
                  <MemberChannelFlow
                    focus={focus}
                    channelId={channelId}
                    snapshot={snapshot}
                    onOpen={() => posts.current?.focus()}
                  />
                )}
              </MemberFlowDetail>
              {snapshot.posts.length ? (
                <ul
                  ref={posts}
                  tabIndex={-1}
                  className="focus-visible:ring-ring divide-y rounded-md border focus-visible:ring-2"
                  aria-label="Channel posts"
                >
                  {snapshot.posts.map((item) => (
                    <li key={item.messageId} className="grid gap-2 px-4 py-3">
                      <div className="flex flex-wrap items-center gap-2">
                        <bdi className="font-mono text-xs wrap-anywhere">{item.sender}</bdi>
                        <span className="text-muted-foreground font-mono text-xs">
                          Revision {item.revision.toString()}
                        </span>
                        <bdi className="text-muted-foreground font-mono text-xs wrap-anywhere">{item.messageId}</bdi>
                      </div>
                      <p className="text-sm wrap-anywhere whitespace-pre-wrap">{item.text}</p>
                      {!snapshot.archived && (
                        <Button
                          className="justify-self-start"
                          size="sm"
                          variant="outline"
                          disabled={busy || full}
                          onClick={() => {
                            post.reset();
                            setPending(undefined);
                            setReply({ id: item.messageId, sender: item.sender });
                          }}
                        >
                          Reply to {item.sender}
                        </Button>
                      )}
                      {item.replyTo ? (
                        <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
                          Reply to <bdi>{item.replyTo}</bdi>
                        </p>
                      ) : null}
                      {item.mentions.length ? (
                        <p className="text-muted-foreground font-mono text-xs wrap-anywhere">
                          Mentions {item.mentions.join(', ')}
                        </p>
                      ) : null}
                    </li>
                  ))}
                </ul>
              ) : (
                <p className="text-muted-foreground text-center text-sm">No posts in this channel view.</p>
              )}

              {snapshot.joined && !snapshot.archived ? (
                <div className="grid gap-3">
                  {reply && (
                    <div className="flex flex-wrap items-center gap-2 text-sm">
                      <span>
                        Replying to <bdi>{reply.sender}</bdi> in this channel
                      </span>
                      <Button
                        size="sm"
                        variant="ghost"
                        disabled={busy}
                        onClick={() => {
                          setReply(undefined);
                          post.reset();
                          setPending(undefined);
                        }}
                      >
                        Cancel reply
                      </Button>
                    </div>
                  )}
                  <Label className="grid gap-2 text-sm">
                    Message
                    <Textarea
                      value={compose}
                      onChange={(event) => {
                        post.reset();
                        setCompose(event.target.value);
                        setPending(undefined);
                      }}
                      disabled={post.isPending}
                      rows={3}
                    />
                  </Label>
                  <Label className="grid gap-2 text-sm">
                    Mentions
                    <Input
                      value={mentions}
                      onChange={(event) => {
                        post.reset();
                        setMentions(event.target.value);
                        setPending(undefined);
                      }}
                      placeholder="agent:remy, person:…"
                      autoComplete="off"
                      spellCheck={false}
                      disabled={post.isPending}
                    />
                  </Label>
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <span className="text-muted-foreground font-mono text-xs">
                      {composeBytes}/{MAX_CHANNEL_TEXT_BYTES} bytes
                      {parsedMentions
                        ? ` · ${parsedMentions.length}/${MAX_CHANNEL_MENTIONS} mentions`
                        : ' · mentions invalid'}
                    </span>
                    <Button
                      disabled={!composeValid || busy || preparing || postsBlocked}
                      onClick={() => {
                        if (!parsedMentions || postsBlocked) return;
                        const stable = pending ?? {
                          requestId: crypto.randomUUID(),
                          expectedRevision: snapshot.revision,
                        };
                        setPending(stable);
                        post.mutate({
                          ...stable,
                          text: compose,
                          ...(parsedMentions.length ? { mentions: parsedMentions } : {}),
                        });
                      }}
                    >
                      {post.isPending ? 'Sending…' : 'Send'}
                    </Button>
                  </div>
                </div>
              ) : null}
            </div>
          ) : commandCode === Code.NotFound ? (
            <div className="grid gap-3">
              <p role="alert" className="text-danger-ink">
                {failure(Code.NotFound)}
              </p>
            </div>
          ) : null}
        </div>
      </div>
    </Card>
  );
}

function unreadPostsLabel(count: number) {
  return count === 1 ? '1 unread post' : `${count} unread posts`;
}

function ChannelDirectory({
  channels,
  channelId,
  busy,
  selectChannel,
}: {
  channels: ChannelSummary[];
  channelId: string;
  busy: boolean;
  selectChannel: (id: string) => void;
}) {
  const pageSize = CHANNEL_PAGE_SIZE;
  const [filter, setFilter] = useState('');
  const [unreadOnly, setUnreadOnly] = useState(false);
  const [page, setPage] = useState(0);
  const countsAvailable = channels.some((row) => row.unreadPosts !== undefined);
  const filteringUnread = unreadOnly && countsAvailable;
  const search = filter.trim().toLowerCase();
  const matches = channels.filter(
    (row) =>
      (!filteringUnread || (row.unreadPosts !== undefined && row.unreadPosts > 0)) &&
      row.channelId.toLowerCase().includes(search),
  );
  const current = Math.min(page, Math.max(0, Math.ceil(matches.length / pageSize) - 1));
  const start = current * pageSize;
  const showControls = channels.length > pageSize || filter.length > 0 || countsAvailable;
  return (
    <>
      {showControls && (
        <div className="flex flex-wrap items-center gap-2">
          <Input
            type="search"
            className="w-full sm:max-w-xs"
            aria-label="Filter channels"
            placeholder="Filter channels"
            value={filter}
            onChange={(event) => {
              setFilter(event.target.value);
              setPage(0);
            }}
          />
          {countsAvailable ? (
            <label className="flex items-center gap-2 text-sm">
              <input
                type="checkbox"
                checked={filteringUnread}
                onChange={(event) => {
                  setUnreadOnly(event.currentTarget.checked);
                  setPage(0);
                }}
              />
              Unread only
            </label>
          ) : null}
          {matches.length > 0 && (
            <span className="text-muted-foreground text-sm">
              {start + 1} to {Math.min(start + pageSize, matches.length)} of {matches.length}
            </span>
          )}
          {matches.length > pageSize && (
            <>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={!current}
                onClick={() => setPage(current - 1)}
              >
                Previous channels
              </Button>
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={start + pageSize >= matches.length}
                onClick={() => setPage(current + 1)}
              >
                Next channels
              </Button>
            </>
          )}
        </div>
      )}
      {filteringUnread && channels.some((row) => row.joined && row.unreadPosts === undefined) && (
        <p className="text-muted-foreground text-sm">Channels with unavailable unread counts are hidden.</p>
      )}
      {matches.length ? (
        <ul className="divide-y rounded-md border" aria-label="Discovered channels">
          {matches.slice(start, start + pageSize).map((item) => (
            <li key={item.channelId} className="flex flex-wrap items-center gap-2 px-3 py-2">
              <Button
                type="button"
                size="sm"
                variant={channelId === item.channelId ? 'default' : 'outline'}
                disabled={busy}
                onClick={() => selectChannel(item.channelId)}
              >
                <bdi className="font-mono wrap-anywhere">{item.channelId}</bdi>
              </Button>
              <Badge variant="secondary">rev {item.revision.toString()}</Badge>
              {item.joined && <Badge variant="secondary">Joined</Badge>}
              {item.archived && <Badge variant="secondary">Archived</Badge>}
              {item.unreadPosts !== undefined && item.unreadPosts > 0 ? (
                <Badge variant="secondary" aria-label={unreadPostsLabel(item.unreadPosts)}>
                  {item.unreadPosts} unread
                </Badge>
              ) : null}
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-muted-foreground text-sm">No matching channels.</p>
      )}
    </>
  );
}
