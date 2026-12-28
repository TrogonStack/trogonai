import { Code, ConnectError } from '@connectrpc/connect';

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

export type ChannelRef = {
  project: string;
  teamId: string;
  channelId: string;
};

export type ChannelClient = {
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

/**
 * Live Connect transport. Parent implements this against TeamChannelService.
 * UI tests inject {@link ChannelClient} through TeamChannelPanel `client`.
 */
export function channelClient(_tag: string): ChannelClient {
  void _tag;
  throw new ConnectError('Channel client transport is not configured.', Code.Unimplemented);
}
