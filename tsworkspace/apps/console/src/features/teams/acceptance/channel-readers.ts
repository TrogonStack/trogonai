import { Code, ConnectError } from '@connectrpc/connect';
import { expect } from 'vitest';

import { channelClient, type ChannelClient, type ChannelRef } from '../channel-client';
import { readThroughPanel } from './channel-ui';

const PROJECT = 'shop';
const TEAM = 'checkout';
const CHANNEL = 'reviews';
const NOTE_REQUEST_ID = 'reviews-note-1';
const NOTE_TEXT = 'Checkout status note.';
const REPLY_TEXT = 'Acknowledged on checkout.';

const ref: ChannelRef = { project: PROJECT, teamId: TEAM, channelId: CHANNEL };

async function outcome<T>(call: Promise<T>): Promise<T | string> {
  try {
    return await call;
  } catch (error) {
    if (error instanceof ConnectError) return Code[error.code];
    throw error;
  }
}

function client(select: () => string): ChannelClient {
  return channelClient(select());
}

async function unreadPosts(select: () => string): Promise<number | undefined> {
  const listed = await client(select).listChannels({ project: PROJECT, teamId: TEAM });
  const row = listed.find((channel) => channel.channelId === CHANNEL);
  expect(row).toMatchObject({ channelId: CHANNEL, joined: true });
  return row?.unreadPosts;
}

async function prepareRotation(asOwner: () => string, asMember: () => string) {
  const source = { ...ref, channelId: 'triage' };
  const target = { ...ref, channelId: 'follow-up' };
  await client(asOwner).createChannel(source);
  await client(asMember).joinChannel({ ...source, expectedRevision: 1n });
  const created = await client(asOwner).createChannel(target);
  const prepare = {
    ...source,
    expectedRevision: 2n,
    successorChannelId: target.channelId,
  };
  expect(await outcome(client(asMember).prepareChannelRotation(prepare))).toBe('PermissionDenied');
  expect(await client(asOwner).prepareChannelRotation(prepare)).toEqual({
    revision: 2n,
    successorRevision: created.revision,
  });
  const rotation = {
    ...prepare,
    successorRevision: created.revision,
  };
  expect(await outcome(client(asMember).rotateChannel(rotation))).toBe('PermissionDenied');
  expect(await client(asOwner).rotateChannel(rotation)).toEqual({ revision: 3n });
  return async () => {
    const archived = await client(asMember).readChannel(source);
    expect(archived).toMatchObject({
      archived: true,
      joined: true,
      cursor: 2n,
      revision: 3n,
      successorChannelId: target.channelId,
    });
    const destination = await client(asMember).readChannel(target);
    expect(destination).toMatchObject({ joined: false, archived: false, posts: [], revision: 1n });
    await client(asMember).joinChannel({ ...target, expectedRevision: destination.revision });
    expect(await client(asMember).readChannel(target)).toMatchObject({ joined: true, cursor: 2n, revision: 2n });
    expect(await client(asOwner).readChannel(target)).toMatchObject({ joined: false, posts: [] });
  };
}

export async function prepareChannel(asOwner: () => string, asMember: () => string) {
  const verifyRotation = await prepareRotation(asOwner, asMember);
  expect(await client(asOwner).createChannel(ref)).toEqual({ revision: 1n });
  expect(await client(asOwner).joinChannel({ ...ref, expectedRevision: 1n })).toEqual({ revision: 2n });
  expect(await client(asMember).joinChannel({ ...ref, expectedRevision: 2n })).toEqual({ revision: 3n });

  const note = {
    ...ref,
    expectedRevision: 3n,
    requestId: NOTE_REQUEST_ID,
    text: NOTE_TEXT,
  };
  const posted = await client(asOwner).postToChannel(note);
  expect(posted.revision).toBe(4n);
  expect(posted.messageId).toBeTruthy();
  expect(await client(asOwner).postToChannel(note)).toEqual(posted);

  const ownerPage = await client(asOwner).readChannel(ref);
  expect(ownerPage).toMatchObject({ revision: 4n, joined: true, cursor: 2n });
  expect(ownerPage.posts).toEqual([
    expect.objectContaining({
      revision: 4n,
      messageId: posted.messageId,
      text: NOTE_TEXT,
      sender: expect.stringMatching(/^person:/),
    }),
  ]);
  const memberPage = await client(asMember).readChannel(ref);
  expect(memberPage).toMatchObject({ revision: 4n, joined: true, cursor: 3n });
  expect(memberPage.posts).toHaveLength(1);
  expect(memberPage.posts[0]?.messageId).toBe(posted.messageId);
  expect(await unreadPosts(asOwner)).toBe(1);
  expect(await unreadPosts(asMember)).toBe(1);

  expect(
    await client(asOwner).advanceReaderCursor({
      ...ref,
      expectedRevision: 4n,
      cursor: posted.revision,
    }),
  ).toEqual({ revision: 5n });
  expect(await unreadPosts(asOwner)).toBe(0);
  expect(await unreadPosts(asMember)).toBe(1);
  expect(await client(asOwner).readChannel(ref)).toMatchObject({
    revision: 5n,
    cursor: 4n,
    posts: [],
  });
  expect(await client(asMember).readChannel(ref)).toMatchObject({
    revision: 5n,
    cursor: 3n,
    posts: [expect.objectContaining({ messageId: posted.messageId, text: NOTE_TEXT })],
  });

  return {
    async afterReplacement() {
      await verifyRotation();
      expect(await unreadPosts(asOwner)).toBe(0);
      expect(await unreadPosts(asMember)).toBe(1);
      expect((await client(asOwner).readChannel(ref)).cursor).toBe(4n);
      expect((await client(asMember).readChannel(ref)).cursor).toBe(3n);

      await readThroughPanel({ member: asMember, reply: REPLY_TEXT }, ref, [NOTE_TEXT]);
      const memberReadsReply = await client(asMember).readChannel(ref);
      expect(memberReadsReply.posts).toHaveLength(2);
      const reply = memberReadsReply.posts[1];
      expect(reply.revision).toBe(6n);
      expect(reply.messageId).toBeTruthy();
      expect(reply.messageId === posted.messageId).toBe(false);

      expect(await unreadPosts(asOwner)).toBe(1);
      expect(await unreadPosts(asMember)).toBe(2);
      const ownerSeesReply = await client(asOwner).readChannel(ref);
      expect(ownerSeesReply.posts[0]?.sender === ownerPage.posts[0]?.sender).toBe(false);
      expect(ownerSeesReply).toMatchObject({ revision: 6n, cursor: 4n });
      expect(ownerSeesReply.posts).toEqual([
        expect.objectContaining({
          revision: 6n,
          messageId: reply.messageId,
          text: REPLY_TEXT,
          replyTo: posted.messageId,
          sender: expect.stringMatching(/^person:/),
        }),
      ]);
    },

    async whileArchived() {
      expect(await outcome(client(asMember).readChannel(ref))).toBe('PermissionDenied');
      expect(
        await outcome(client(asMember).postToChannel({ ...note, expectedRevision: 6n, requestId: 'while-archived' })),
      ).toBe('PermissionDenied');
    },

    async revokeWhileReading(revoke: () => Promise<void>) {
      await readThroughPanel({ administrator: asOwner, revoke }, ref, [REPLY_TEXT]);
    },

    async afterRevocation() {
      expect(await outcome(client(asOwner).listChannels({ project: PROJECT, teamId: TEAM }))).toBe('PermissionDenied');
      expect(await outcome(client(asOwner).readChannel(ref))).toBe('PermissionDenied');
      expect(
        await outcome(client(asOwner).postToChannel({ ...note, expectedRevision: 6n, requestId: 'after-revocation' })),
      ).toBe('PermissionDenied');

      const memberStillReads = await client(asMember).readChannel(ref);
      expect(memberStillReads.joined).toBe(true);
      expect(memberStillReads.revision).toBe(6n);
      expect(memberStillReads.posts.map((post) => post.text)).toEqual([NOTE_TEXT, REPLY_TEXT]);
      await readThroughPanel({ member: asMember }, ref, [NOTE_TEXT, REPLY_TEXT]);
    },
  };
}
