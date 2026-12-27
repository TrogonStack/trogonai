import { describe, expect, it } from 'vitest';

import { legacyBoardDestination } from './legacy-entry';

describe('legacyBoardDestination', () => {
  it('opens the boards list without a board', () => {
    expect(legacyBoardDestination({})).toEqual({ to: '/boards' });
    expect(legacyBoardDestination({ board: '', issue: 'iss-1' })).toEqual({ to: '/boards' });
  });

  it('opens a board issues list', () => {
    expect(legacyBoardDestination({ board: 'brd' })).toEqual({
      to: '/boards/$boardId/issues',
      params: { boardId: 'brd' },
    });
  });

  it('opens an issue, keeping the comment to reveal', () => {
    expect(legacyBoardDestination({ board: 'brd', issue: 'iss-1', comment: 'msg-3' })).toEqual({
      to: '/boards/$boardId/issues/$issueId',
      params: { boardId: 'brd', issueId: 'iss-1' },
      search: { comment: 'msg-3' },
    });
    expect(legacyBoardDestination({ board: 'brd', issue: 42 })).toEqual({
      to: '/boards/$boardId/issues/$issueId',
      params: { boardId: 'brd', issueId: '42' },
      search: {},
    });
  });

  it('opens an artifact permalink with its version', () => {
    expect(legacyBoardDestination({ board: 'brd', issue: 'iss-1', artifact: 2, version: '5' })).toEqual({
      to: '/boards/$boardId/artifacts',
      params: { boardId: 'brd' },
      search: { issue: 'iss-1', artifact: '2', version: '5' },
    });
    expect(legacyBoardDestination({ board: 'brd', issue: 'iss-1', artifact: '2' })).toEqual({
      to: '/boards/$boardId/artifacts',
      params: { boardId: 'brd' },
      search: { issue: 'iss-1', artifact: '2' },
    });
  });
});
