import { Code, ConnectError, createClient } from '@connectrpc/connect';
import { teamChannel } from '@trogonai/proto';

import { teamTransport } from './team-transport';

/** Proto `PostToChannelRequest.text` max_bytes. */
export const MAX_CHANNEL_TEXT_BYTES = 2048;

export type ChannelPost = {
  revision: bigint;
  messageId: string;
  sender: string;
  text: string;
  replyTo?: string;
  mentions: string[];
};

export type ChannelSnapshot = {
  revision: bigint;
  joined: boolean;
  archived: boolean;
  cursor: bigint;
  posts: ChannelPost[];
};

export type ChannelSummary = {
  channelId: string;
  revision: bigint;
  joined: boolean;
  archived: boolean;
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

function snapshot(reply: teamChannel.ReadChannelResponse): ChannelSnapshot {
  const { revision, joined, archived, cursor } = reply;
  if (!revision || cursor > revision || (joined ? !cursor : cursor || reply.posts.length) || reply.posts.length > 128)
    invalid();
  let previous = cursor;
  const seen = new Set<string>();
  const posts = reply.posts.map(({ revision: position, messageId, sender, text, replyTo, mentions }) => {
    if (
      position <= previous ||
      position > revision ||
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
  return { revision, joined, archived, cursor, posts };
}

export function hasControlChar(value: string) {
  for (const char of value) {
    const code = char.codePointAt(0);
    if (code !== undefined && (code <= 0x1f || (code >= 0x7f && code <= 0x9f))) return true;
  }
  return false;
}

function summaries(reply: teamChannel.ListChannelsResponse): ChannelSummary[] {
  const seen = new Set<string>();
  return reply.channels.map(({ channelId, revision, joined, archived }) => {
    if (
      !channelId ||
      channelId.trim() !== channelId ||
      textByteLength(channelId) > 128 ||
      hasControlChar(channelId) ||
      !revision ||
      seen.has(channelId)
    )
      invalid();
    seen.add(channelId);
    return { channelId, revision, joined, archived };
  });
}

export function channelClient(tag: string): ChannelClient {
  const client = createClient(teamChannel.TeamChannelService, teamTransport(tag));
  return {
    async listChannels(input) {
      const reply = await client.listChannels(
        { projectId: { value: input.project }, teamId: { value: input.teamId } },
        { signal: input.signal },
      );
      return summaries(reply);
    },
    async readChannel(input) {
      const reply = await client.readChannel({ ...scope(input), limit: input.limit }, { signal: input.signal });
      return snapshot(reply);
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
