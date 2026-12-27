import { create } from '@bufbuild/protobuf';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { board } from '@trogonai/proto';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { reactionGlyph, reactionIds, reactionName } from './model';
import { reactionCatalog } from './reaction-catalog';
import { fakeClient, message, renderInspector, thread } from './test-support';

const open = { channel: 'general', thread: 't-1' };

beforeEach(() => localStorage.clear());

describe('reaction catalog', () => {
  it('carries the Board picker catalog in picker order', () => {
    expect(reactionCatalog).toHaveLength(104);
    expect(reactionIds.slice(0, 11)).toEqual([
      'thumbs_up',
      'thumbs_down',
      'heart',
      'smile',
      'laugh',
      'check',
      'eyes',
      'clap',
      'party',
      'rocket',
      '100',
    ]);
    expect(new Set(reactionIds).size).toBe(reactionIds.length);
    for (const [id, glyph] of reactionCatalog) {
      expect(id, id).toMatch(/^[a-z0-9_]+$/);
      expect(glyph, id).not.toContain('\u{FE0F}');
    }
  });

  it('names reactions and shows text-default glyphs as emoji, like the old picker', () => {
    expect(reactionName('party')).toBe('Celebrate');
    expect(reactionName('thumbs_up')).toBe('Thumbs up');
    expect(reactionName('100')).toBe('100');
    expect(reactionGlyph('smile')).toBe('\u{1F60A}');
    expect(reactionGlyph('heart')).toBe('\u{2764}\u{FE0F}');
    expect(reactionGlyph('arrow_down')).toBe('\u{2B07}\u{FE0F}');
    expect(reactionGlyph('rocket')).toBe('\u{1F680}');
    expect(reactionGlyph('custom')).toBe('custom');
  });

  it('offers every catalog emoji in the picker and toggles the viewer reaction', async () => {
    const changeMessageReaction = vi.fn(async (..._args: any[]) => create(board.WriteResponseSchema, {}));
    renderInspector(
      fakeClient({
        changeMessageReaction,
        getThread: vi.fn(async (..._args: any[]) =>
          thread('t-1', [
            message('m-1', 'x', {
              reactions: [
                create(board.MessageReactionSchema, { emoji: 'party', count: 3, viewerReacted: true }),
                create(board.MessageReactionSchema, { emoji: 'heart', count: 1, viewerReacted: false }),
              ],
            }),
          ]),
        ),
      }),
      open,
    );
    const group = await screen.findByRole('group', { name: 'Reactions' });
    const celebrate = within(group).getByRole('button', { name: 'Celebrate, 3 reactions' });
    expect(celebrate).toHaveTextContent('\u{1F389} 3');
    expect(celebrate).toHaveAttribute('aria-pressed', 'true');
    const heart = within(group).getByRole('button', { name: 'Heart, 1 reaction' });
    expect(heart).toHaveTextContent('\u{2764}\u{FE0F} 1');
    expect(heart).toHaveAttribute('aria-pressed', 'false');

    await userEvent.click(within(group).getByText('Add reaction'));
    const choices = [...group.querySelectorAll('details button')];
    expect(choices.map((choice) => choice.getAttribute('aria-label'))).toEqual(reactionIds.map(reactionName));
    expect(choices.map((choice) => choice.getAttribute('title'))).toEqual(reactionIds.map(reactionName));
    expect(choices.map((choice) => choice.textContent)).toEqual(reactionIds.map(reactionGlyph));
    expect(within(group).getByRole('button', { name: 'Celebrate' })).toHaveAttribute('aria-pressed', 'true');

    await userEvent.click(within(group).getByRole('button', { name: 'Celebrate' }));
    await waitFor(() => expect(changeMessageReaction).toHaveBeenCalledTimes(1));
    expect(changeMessageReaction.mock.calls[0]![0]).toMatchObject({ emoji: 'party', remove: true });
    await userEvent.click(within(group).getByRole('button', { name: 'Eyes' }));
    await waitFor(() => expect(changeMessageReaction).toHaveBeenCalledTimes(2));
    expect(changeMessageReaction.mock.calls[1]![0]).toMatchObject({ emoji: 'eyes', remove: false });
  });
});

describe('reactions across live updates', () => {
  const reaction = (emoji: string, count: number, viewerReacted = false) =>
    create(board.MessageReactionSchema, { emoji, count, viewerReacted });

  // Opens a thread whose message takes on new reactions when another person reacts.
  async function openLiveMessage(...initial: board.MessageReaction[]) {
    let reactions = initial;
    let wake!: () => void;
    let changed = new Promise<void>((resolve) => (wake = resolve));
    renderInspector(
      fakeClient({
        getThread: vi.fn(async (..._args: any[]) => thread('t-1', [message('m-1', 'x', { reactions })])),
        tail: async function* () {
          while (true) {
            await changed;
            changed = new Promise<void>((resolve) => (wake = resolve));
            yield create(board.EventSchema, { kind: 'reaction.added', threadId: 't-1' });
          }
        },
      }),
      open,
    );
    return {
      group: within(await screen.findByRole('group', { name: 'Reactions' })),
      update: (...next: board.MessageReaction[]) => {
        reactions = next;
        wake();
      },
    };
  }

  it('keeps an open picker with its selection and focus', async () => {
    const { group, update } = await openLiveMessage(reaction('party', 3, true), reaction('heart', 1));
    await userEvent.click(group.getByText('Add reaction'));
    const choice = group.getByRole('button', { name: 'Celebrate' });
    choice.focus();

    update(reaction('eyes', 1), reaction('party', 4, true), reaction('heart', 2));
    expect(await group.findByRole('button', { name: 'Heart, 2 reactions' })).toBeInTheDocument();
    expect(choice.closest('details')).toHaveAttribute('open');
    expect(group.getByRole('button', { name: 'Celebrate' })).toHaveFocus();
    expect(group.getByRole('button', { name: 'Celebrate' })).toHaveAttribute('aria-pressed', 'true');
    expect(group.getByRole('button', { name: 'Heart' })).toHaveAttribute('aria-pressed', 'false');
  });

  it('keeps focus on a counted reaction and moves it to the picker once that reaction is gone', async () => {
    const { group, update } = await openLiveMessage(reaction('heart', 1));
    group.getByRole('button', { name: 'Heart, 1 reaction' }).focus();

    update(reaction('eyes', 1), reaction('heart', 2));
    expect(await group.findByRole('button', { name: 'Heart, 2 reactions' })).toHaveFocus();

    update(reaction('eyes', 1));
    await waitFor(() => expect(group.queryByRole('button', { name: 'Heart, 2 reactions' })).toBeNull());
    expect(group.getByText('Add reaction')).toHaveFocus();
  });

  it('leaves focus where the viewer moved it when a counted reaction goes away', async () => {
    const { group, update } = await openLiveMessage(reaction('heart', 1), reaction('eyes', 1));
    group.getByRole('button', { name: 'Heart, 1 reaction' }).focus();
    const reply = within(screen.getByRole('form', { name: 'Reply' })).getByLabelText('Reply');
    reply.focus();

    update(reaction('eyes', 1));
    await waitFor(() => expect(group.queryByRole('button', { name: 'Heart, 1 reaction' })).toBeNull());
    expect(reply).toHaveFocus();
  });
});
