import { Code, ConnectError } from '@connectrpc/connect';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { ArchiveIcon, MessagesSquareIcon, RefreshCwIcon } from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';

import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Card, CardHeader, CardTitle } from '@/components/ui/card';
import { Input } from '@/components/ui/input';
import { Label } from '@/components/ui/label';
import { Textarea } from '@/components/ui/textarea';

import {
  channelClient,
  MAX_CHANNEL_TEXT_BYTES,
  textByteLength,
  type ChannelClient,
  type ChannelSnapshot,
} from './channel-client';

function channelKey(tag: string, project: string, teamId: string, channelId: string) {
  return ['team-channel', tag, project, teamId, channelId] as const;
}

function failure(code: Code) {
  switch (code) {
    case Code.PermissionDenied:
      return 'You do not have access to this channel.';
    case Code.NotFound:
      return 'No channel found. Create it or check the channel ID.';
    case Code.InvalidArgument:
      return 'Check the channel ID and message text.';
    case Code.FailedPrecondition:
      return 'This channel changed. Refresh and try again.';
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

function useResolvedClient(tag: string, client: ChannelClient | undefined) {
  return useMemo(() => client ?? channelClient(tag), [client, tag]);
}

export function TeamChannelPanel({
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
  /** Test and parent seam; defaults to {@link channelClient}(tag). */
  client?: ChannelClient;
}) {
  const queries = useQueryClient();
  const transport = useResolvedClient(tag, client);
  const scope = `${tag}\0${project}\0${teamId}`;
  const [boundScope, setBoundScope] = useState(scope);
  const [draftId, setDraftId] = useState('');
  const [channelId, setChannelId] = useState('');
  const [expired, setExpired] = useState(false);
  const [denied, setDenied] = useState(false);
  const [reviewing, setReviewing] = useState(false);
  const [compose, setCompose] = useState('');
  const [requestId, setRequestId] = useState<string>();
  if (boundScope !== scope) {
    setBoundScope(scope);
    setDraftId('');
    setChannelId('');
    setExpired(false);
    setDenied(false);
    setReviewing(false);
    setCompose('');
    setRequestId(undefined);
  }
  const key = channelKey(tag, project, teamId, channelId);
  const active = !!channelId && !expired && !denied;

  useEffect(() => {
    queries.removeQueries({ queryKey: ['team-channel', tag] });
  }, [scope, tag, queries]);

  const query = useQuery({
    queryKey: key,
    queryFn: ({ signal }) => transport.readChannel({ project, teamId, channelId, signal }),
    enabled: active,
    retry: false,
    refetchOnWindowFocus: false,
    gcTime: 0,
    networkMode: 'always',
  });

  const queryFailure = query.error ?? query.failureReason;
  const error = denied
    ? Code.PermissionDenied
    : queryFailure && ConnectError.from(queryFailure).code;

  useEffect(() => {
    if (error === Code.Unauthenticated) {
      setExpired(true);
      queries.removeQueries({ queryKey: key });
      onUnauthenticated();
    }
  }, [error, onUnauthenticated, queries, key]);

  useEffect(() => {
    if (!active) return;
    const stop = () => {
      void queries.cancelQueries({ queryKey: key });
    };
    return stop;
  }, [active, key, queries]);

  const onAuthFailure = (code: Code) => {
    if (code === Code.Unauthenticated) {
      setExpired(true);
      queries.removeQueries({ queryKey: key });
      onUnauthenticated();
      return true;
    }
    if (code === Code.PermissionDenied) {
      setDenied(true);
      queries.removeQueries({ queryKey: key });
      return true;
    }
    return false;
  };

  const refresh = () => {
    if (!channelId) return;
    setReviewing(true);
    setDenied(false);
    void query
      .refetch()
      .then((result) => {
        if (!result.error) return;
        onAuthFailure(ConnectError.from(result.error).code);
      })
      .finally(() => setReviewing(false));
  };

  const create = useMutation({
    mutationFn: (nextChannelId: string) =>
      transport.createChannel({ project, teamId, channelId: nextChannelId }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: async (_result, nextChannelId) => {
      setChannelId(nextChannelId);
      setDraftId(nextChannelId);
      setDenied(false);
      await queries.invalidateQueries({ queryKey: channelKey(tag, project, teamId, nextChannelId) });
    },
  });

  const join = useMutation({
    mutationFn: (expectedRevision: bigint) =>
      transport.joinChannel({ project, teamId, channelId, expectedRevision }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      void queries.invalidateQueries({ queryKey: key });
    },
  });

  const leave = useMutation({
    mutationFn: (expectedRevision: bigint) =>
      transport.leaveChannel({ project, teamId, channelId, expectedRevision }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      void queries.invalidateQueries({ queryKey: key });
    },
  });

  const archive = useMutation({
    mutationFn: (expectedRevision: bigint) =>
      transport.archiveChannel({ project, teamId, channelId, expectedRevision }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      void queries.invalidateQueries({ queryKey: key });
    },
  });

  const post = useMutation({
    mutationFn: ({
      expectedRevision,
      requestId,
      text,
    }: {
      expectedRevision: bigint;
      requestId: string;
      text: string;
    }) =>
      transport.postToChannel({
        project,
        teamId,
        channelId,
        expectedRevision,
        requestId,
        text,
      }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      setCompose('');
      setRequestId(undefined);
      void queries.invalidateQueries({ queryKey: key });
    },
  });

  const markRead = useMutation({
    mutationFn: ({ expectedRevision, cursor }: { expectedRevision: bigint; cursor: bigint }) =>
      transport.advanceReaderCursor({ project, teamId, channelId, expectedRevision, cursor }),
    onError: (err) => {
      onAuthFailure(ConnectError.from(err).code);
    },
    onSuccess: () => {
      void queries.invalidateQueries({ queryKey: key });
    },
  });

  if (expired || error === Code.Unauthenticated) return null;

  const snapshot = error || reviewing || !channelId ? undefined : query.data;
  const loading = active && ((!denied && query.isPending) || reviewing);
  const composeBytes = textByteLength(compose);
  const composeValid = compose.trim().length > 0 && composeBytes <= MAX_CHANNEL_TEXT_BYTES;
  const displayed = snapshot ? lastDisplayedRevision(snapshot) : undefined;
  const canMarkRead =
    !!snapshot?.joined && displayed !== undefined && displayed > snapshot.cursor && displayed <= snapshot.revision;
  const busy =
    create.isPending ||
    join.isPending ||
    leave.isPending ||
    archive.isPending ||
    post.isPending ||
    markRead.isPending ||
    query.isFetching ||
    reviewing;

  const commandError =
    create.error ||
    join.error ||
    leave.error ||
    archive.error ||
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
        {channelId ? (
          <Button type="button" variant="outline" size="sm" disabled={busy} onClick={refresh}>
            <RefreshCwIcon aria-hidden /> Refresh channel
          </Button>
        ) : null}
      </CardHeader>
      <div className="grid gap-4 p-4">
        <form
          className="flex flex-wrap items-end gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            const next = draftId.trim();
            if (!next) return;
            create.reset();
            join.reset();
            leave.reset();
            archive.reset();
            post.reset();
            markRead.reset();
            setCompose('');
            setRequestId(undefined);
            setDenied(false);
            setExpired(false);
            setChannelId(next);
          }}
        >
          <label className="grid min-w-[12rem] flex-1 gap-2 text-sm">
            Channel ID
            <Input
              value={draftId}
              onChange={(event) => setDraftId(event.target.value)}
              autoComplete="off"
              spellCheck={false}
              disabled={busy && !!channelId}
            />
          </label>
          <Button type="submit" disabled={!draftId.trim() || busy}>
            Read channel
          </Button>
          <Button
            type="button"
            variant="outline"
            disabled={!draftId.trim() || create.isPending || expired}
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
          {!channelId ? (
            <p className="text-muted-foreground text-sm">Choose a channel ID to read membership and posts.</p>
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

              <div className="flex flex-wrap gap-2">
                {!snapshot.archived && !snapshot.joined && (
                  <Button
                    size="sm"
                    disabled={busy}
                    onClick={() => {
                      join.reset();
                      join.mutate(snapshot.revision);
                    }}
                  >
                    Join
                  </Button>
                )}
                {!snapshot.archived && snapshot.joined && (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy}
                    onClick={() => {
                      leave.reset();
                      leave.mutate(snapshot.revision);
                    }}
                  >
                    Leave
                  </Button>
                )}
                {!snapshot.archived && (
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
                {canMarkRead && displayed !== undefined && (
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={busy}
                    onClick={() => {
                      markRead.reset();
                      markRead.mutate({ expectedRevision: snapshot.revision, cursor: displayed });
                    }}
                  >
                    Mark read through {displayed.toString()}
                  </Button>
                )}
              </div>

              {commandCode && (
                <p role="alert" className="text-danger-ink">
                  {failure(commandCode)}
                </p>
              )}

              {snapshot.posts.length ? (
                <ul className="divide-y rounded-md border" aria-label="Channel posts">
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
                  <Label className="grid gap-2 text-sm">
                    Message
                    <Textarea
                      value={compose}
                      onChange={(event) => {
                        post.reset();
                        setCompose(event.target.value);
                        setRequestId(undefined);
                      }}
                      disabled={post.isPending}
                      rows={3}
                    />
                  </Label>
                  <div className="flex flex-wrap items-center justify-between gap-3">
                    <span className="text-muted-foreground font-mono text-xs">
                      {composeBytes}/{MAX_CHANNEL_TEXT_BYTES} bytes
                    </span>
                    <Button
                      disabled={!composeValid || busy}
                      onClick={() => {
                        const stable = requestId ?? crypto.randomUUID();
                        setRequestId(stable);
                        post.mutate({
                          expectedRevision: snapshot.revision,
                          requestId: stable,
                          text: compose,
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
              <Button
                type="button"
                disabled={create.isPending}
                onClick={() => {
                  create.reset();
                  create.mutate(channelId);
                }}
              >
                Create channel
              </Button>
            </div>
          ) : null}
        </div>
      </div>
    </Card>
  );
}
