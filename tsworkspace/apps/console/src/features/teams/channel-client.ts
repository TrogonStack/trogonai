import { isFieldSet } from '@bufbuild/protobuf';
import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamChannel } from '@trogonai/proto';

import { teamTransport } from './team-transport';

/** Proto `PostToChannelRequest.text` max_bytes. */
export const MAX_CHANNEL_TEXT_BYTES = 2048;

/** Host default when `ReadChannelRequest.limit` is omitted or zero. */
export const CHANNEL_READ_LIMIT = 32;

const CHANNEL_PAGE_SIZE = 128;
const CHANNEL_PAGE_LIMIT = 32;
export const CHANNEL_LIST_LIMIT = 4096;
/** Original per-channel event ceiling before protected recovery history. */
export const CHANNEL_HISTORY_LIMIT = 4096n;
/**
 * Inclusive logical revision ceiling while recovery history is available
 * (`CHANNEL_HISTORY_LIMIT` + 8192 recovery events).
 */
export const CHANNEL_RECOVERY_REVISION_MAX = 12288n;

export type ChannelPost = {
  revision: bigint;
  messageId: string;
  sender: string;
  text: string;
  replyTo?: string;
  mentions: string[];
};

/** Authoritative remaining post headroom. Absent on older hosts or when not joined open. */
export type ChannelPostCapacity = 'available' | 'low' | 'exhausted';

export type ChannelSnapshot = {
  revision: bigint;
  joined: boolean;
  archived: boolean;
  cursor: bigint;
  posts: ChannelPost[];
  postCapacity?: ChannelPostCapacity;
  /** Present after rotation; authorized readers may see it even when unjoined. */
  successorChannelId?: string;
  /**
   * Upgraded hosts only, at or past the original history ceiling. When true,
   * administrators may archive or link a successor and members may leave or
   * mark the final post; never joins or new posts. Omitted at revision 4096
   * means a read-only older host.
   */
  recoveryAvailable?: true;
};

export type ChannelSummary = {
  channelId: string;
  revision: bigint;
  joined: boolean;
  archived: boolean;
  /** Joined members only, including archived. Zero is known; omitted means unknown. */
  unreadPosts?: number;
};

export type ChannelRef = {
  project: string;
  teamId: string;
  channelId: string;
};

export type ChannelClient = {
  listChannels(input: { project: string; teamId: string; signal?: AbortSignal }): Promise<ChannelSummary[]>;
  readChannel(
    input: ChannelRef & {
      limit?: number;
      /** Exclusive continuation; omit to read from the durable reader cursor. */
      afterRevision?: bigint;
      signal?: AbortSignal;
    },
  ): Promise<ChannelSnapshot>;
  createChannel(input: ChannelRef & { signal?: AbortSignal }): Promise<{ revision: bigint }>;
  joinChannel(
    input: ChannelRef & {
      expectedRevision: bigint;
      signal?: AbortSignal;
    },
  ): Promise<{ revision: bigint }>;
  leaveChannel(
    input: ChannelRef & {
      expectedRevision: bigint;
      signal?: AbortSignal;
    },
  ): Promise<{ revision: bigint }>;
  archiveChannel(
    input: ChannelRef & {
      expectedRevision: bigint;
      signal?: AbortSignal;
    },
  ): Promise<{ revision: bigint }>;
  prepareChannelRotation(
    input: ChannelRef & {
      expectedRevision: bigint;
      successorChannelId: string;
      signal?: AbortSignal;
    },
  ): Promise<{ revision: bigint; successorRevision: bigint }>;
  rotateChannel(
    input: ChannelRef & {
      expectedRevision: bigint;
      successorChannelId: string;
      successorRevision: bigint;
      signal?: AbortSignal;
    },
  ): Promise<{ revision: bigint }>;
  postToChannel(
    input: ChannelRef & {
      expectedRevision: bigint;
      requestId: string;
      text: string;
      replyTo?: string;
      mentions?: string[];
      signal?: AbortSignal;
    },
  ): Promise<{ revision: bigint; messageId: string }>;
  advanceReaderCursor(
    input: ChannelRef & {
      expectedRevision: bigint;
      cursor: bigint;
      signal?: AbortSignal;
    },
  ): Promise<{ revision: bigint }>;
};

export function textByteLength(value: string) {
  return new TextEncoder().encode(value).byteLength;
}

function scope(input: ChannelRef) {
  return { projectId: { value: input.project }, teamId: { value: input.teamId }, channelId: input.channelId };
}

function mutation(input: ChannelRef & { expectedRevision: bigint }) {
  return { ...scope(input), expectedRevision: input.expectedRevision };
}

function invalid(): never {
  throw new ConnectError('Invalid channel response.', Code.DataLoss);
}

function receipt(reply: { revision: bigint }, previous: bigint) {
  if (reply.revision !== previous + 1n) invalid();
  return { revision: reply.revision };
}

function postCapacityBand(reply: teamChannel.ReadChannelResponse): ChannelPostCapacity | undefined {
  if (!isFieldSet(reply, teamChannel.ReadChannelResponseSchema.field.postCapacity)) return undefined;
  if (!reply.joined || !isFieldSet(reply, teamChannel.ReadChannelResponseSchema.field.archived) || reply.archived)
    invalid();
  switch (reply.postCapacity) {
    case teamChannel.ChannelPostCapacity.AVAILABLE:
      return 'available';
    case teamChannel.ChannelPostCapacity.LOW:
      return 'low';
    case teamChannel.ChannelPostCapacity.EXHAUSTED:
      return 'exhausted';
    default:
      invalid();
  }
}

function successorChannelId(reply: teamChannel.ReadChannelResponse, channelId: string): string | undefined {
  if (!isFieldSet(reply, teamChannel.ReadChannelResponseSchema.field.successorChannelId)) return undefined;
  const successor = reply.successorChannelId;
  // Discovery metadata is only valid on an archived channel and must name a different ID.
  if (
    !isFieldSet(reply, teamChannel.ReadChannelResponseSchema.field.archived) ||
    !reply.archived ||
    !opaqueChannelId(successor) ||
    successor === channelId
  )
    invalid();
  return successor;
}

function recoveryAvailableFlag(
  reply: teamChannel.ReadChannelResponse,
  postCapacity: ChannelPostCapacity | undefined,
): true | undefined {
  if (!reply.recoveryAvailable) return undefined;
  if (
    reply.revision < CHANNEL_HISTORY_LIMIT ||
    reply.revision > CHANNEL_RECOVERY_REVISION_MAX ||
    reply.cursor > CHANNEL_HISTORY_LIMIT ||
    (postCapacity !== undefined && postCapacity !== 'exhausted')
  ) {
    invalid();
  }
  return true;
}

function snapshot(
  reply: teamChannel.ReadChannelResponse,
  afterRevision: bigint | undefined,
  limit: number,
  channelId: string,
): ChannelSnapshot {
  const { revision, joined, archived, cursor } = reply;
  if (
    !revision ||
    cursor > revision ||
    (afterRevision !== undefined && afterRevision > revision) ||
    (joined ? !cursor : cursor || reply.posts.length) ||
    reply.posts.length > limit ||
    reply.posts.length > 128
  )
    invalid();
  const postCapacity = postCapacityBand(reply);
  const successor = successorChannelId(reply, channelId);
  const recoveryAvailable = recoveryAvailableFlag(reply, postCapacity);
  // Continuation is exclusive and post-based so non-post revisions never skip a message.
  let previous = afterRevision !== undefined && afterRevision > cursor ? afterRevision : cursor;
  const seen = new Set<string>();
  const posts = reply.posts.map(({ revision: position, messageId, sender, text, replyTo, mentions }) => {
    if (
      position <= previous ||
      position > revision ||
      (recoveryAvailable && position > CHANNEL_HISTORY_LIMIT) ||
      !messageId ||
      seen.has(messageId) ||
      !sender ||
      !text.trim() ||
      textByteLength(text) > MAX_CHANNEL_TEXT_BYTES ||
      mentions.length > 128 ||
      new Set(mentions).size !== mentions.length
    )
      invalid();
    previous = position;
    seen.add(messageId);
    return { revision: position, messageId, sender, text, replyTo: replyTo || undefined, mentions };
  });
  return {
    revision,
    joined,
    archived,
    cursor,
    posts,
    ...(postCapacity !== undefined ? { postCapacity } : {}),
    ...(successor !== undefined ? { successorChannelId: successor } : {}),
    ...(recoveryAvailable !== undefined ? { recoveryAvailable } : {}),
  };
}

export function hasControlChar(value: string) {
  for (const char of value) {
    const code = char.codePointAt(0);
    if (code !== undefined && (code <= 0x1f || (code >= 0x7f && code <= 0x9f))) return true;
  }
  return false;
}

function opaqueChannelId(channelId: string) {
  return (
    !!channelId && channelId.trim() === channelId && textByteLength(channelId) <= 128 && !hasControlChar(channelId)
  );
}

// The host orders UTF-8 bytes. UTF-16 string comparison would put
// supplementary characters before IDs starting with U+E000.
function precedes(left: Uint8Array, right: Uint8Array) {
  for (let i = 0; i < Math.min(left.length, right.length); i++) {
    if (left[i] !== right[i]) return left[i]! < right[i]!;
  }
  return left.length < right.length;
}

function unreadPostCount(channel: teamChannel.ChannelSummary): number | undefined {
  if (!isFieldSet(channel, teamChannel.ChannelSummarySchema.field.unreadPosts)) return undefined;
  // Creation, membership and any archive each occupy a non-post revision.
  const minimum = channel.archived ? 3n : 2n;
  if (
    !channel.joined ||
    !isFieldSet(channel, teamChannel.ChannelSummarySchema.field.archived) ||
    BigInt(channel.unreadPosts) + minimum > channel.revision
  )
    invalid();
  return channel.unreadPosts;
}

function summaries(reply: teamChannel.ListChannelsResponse, after: string): ChannelSummary[] {
  if (reply.channels.length > CHANNEL_PAGE_SIZE) invalid();
  const encoder = new TextEncoder();
  let previous = encoder.encode(after);
  const page = reply.channels.map((channel) => {
    const { channelId, revision, joined, archived } = channel;
    if (!opaqueChannelId(channelId) || !revision) invalid();
    const current = encoder.encode(channelId);
    if (!precedes(previous, current)) invalid();
    previous = current;
    const unreadPosts = unreadPostCount(channel);
    return {
      channelId,
      revision,
      joined,
      archived,
      ...(unreadPosts !== undefined ? { unreadPosts } : {}),
    };
  });
  if (reply.nextAfterChannelId && reply.nextAfterChannelId !== page.at(-1)?.channelId) invalid();
  return page;
}

export function channelClient(tag: string): ChannelClient {
  const client = createClient(teamChannel.TeamChannelService, teamTransport(tag));
  return {
    async listChannels(input) {
      const collected: ChannelSummary[] = [];
      let afterChannelId = '';
      for (let requests = 0; requests < CHANNEL_PAGE_LIMIT; requests++) {
        const reply = await client.listChannels(
          {
            projectId: { value: input.project },
            teamId: { value: input.teamId },
            pageSize: CHANNEL_PAGE_SIZE,
            ...(afterChannelId ? { afterChannelId } : {}),
          },
          { signal: input.signal },
        );
        const page = summaries(reply, afterChannelId);
        if (collected.length + page.length > CHANNEL_LIST_LIMIT) invalid();
        collected.push(...page);
        if (!reply.nextAfterChannelId) return collected;
        afterChannelId = reply.nextAfterChannelId;
      }
      invalid();
    },
    async readChannel(input) {
      const limit = input.limit ?? CHANNEL_READ_LIMIT;
      const reply = await client.readChannel(
        { ...scope(input), limit, afterRevision: input.afterRevision },
        { signal: input.signal },
      );
      return snapshot(reply, input.afterRevision, limit, input.channelId);
    },
    async createChannel(input) {
      return receipt(await client.createChannel(scope(input), { signal: input.signal }), 0n);
    },
    async joinChannel(input) {
      return receipt(await client.joinChannel(mutation(input), { signal: input.signal }), input.expectedRevision);
    },
    async leaveChannel(input) {
      return receipt(await client.leaveChannel(mutation(input), { signal: input.signal }), input.expectedRevision);
    },
    async archiveChannel(input) {
      return receipt(await client.archiveChannel(mutation(input), { signal: input.signal }), input.expectedRevision);
    },
    async prepareChannelRotation(input) {
      const reply = await client.prepareChannelRotation(
        {
          ...mutation(input),
          successorChannelId: input.successorChannelId,
        },
        { signal: input.signal },
      );
      if (reply.revision !== input.expectedRevision || !reply.successorRevision) invalid();
      return { revision: reply.revision, successorRevision: reply.successorRevision };
    },
    async rotateChannel(input) {
      return receipt(
        await client.rotateChannel(
          {
            ...mutation(input),
            successorChannelId: input.successorChannelId,
            successorRevision: input.successorRevision,
          },
          { signal: input.signal },
        ),
        input.expectedRevision,
      );
    },
    async postToChannel(input) {
      const { requestId, text, replyTo, mentions, signal } = input;
      const reply = await client.postToChannel({ ...mutation(input), requestId, text, replyTo, mentions }, { signal });
      if (!reply.messageId) invalid();
      return { ...receipt(reply, input.expectedRevision), messageId: reply.messageId };
    },
    async advanceReaderCursor(input) {
      const reply = await client.advanceReaderCursor(
        { ...mutation(input), cursor: input.cursor },
        { signal: input.signal },
      );
      return receipt(reply, input.expectedRevision);
    },
  };
}
