import { board } from '@trogonai/proto';
import { describe, expect, it } from 'vitest';

import { multiField, validDate } from './model';
import { groupLanes, optionsOf, presentationOf, searchText, sortOf, withSort } from './model';
import { defId, optId, issue } from './test-support';

describe('sort token', () => {
  it('is replaced, not duplicated, and stripped from the search text', () => {
    expect(withSort('label:bug sort:created-asc', 'updated-desc')).toBe('label:bug sort:updated-desc');
    expect(withSort('label:bug sort:updated-desc', '')).toBe('label:bug');
    expect(sortOf('x sort:created-asc')).toBe('created-asc');
    expect(sortOf('x sort:bogus')).toBe('');
    expect(searchText('x sort:created-asc')).toBe('x');
  });
});

describe('groupLanes', () => {
  const a = issue(1n, 'a', { milestone: 'v2' });
  const b = issue(2n, 'b', { milestone: 'v1' });
  const c = issue(3n, 'c');

  it('puts the empty group last', () => {
    const lanes = groupLanes([a, b, c], { kind: 'milestone' });
    expect(lanes.map((lane) => lane.title)).toEqual(['v1', 'v2', 'No milestone']);
  });

  it('shows a multi-select issue in each lane in option order', () => {
    const multi = issue(4n, 'm', { tenantFields: { [defId.platforms]: multiField([optId.mac, optId.linux]) } });
    const none = issue(5n, 'n');
    const lanes = groupLanes(
      [multi, none],
      { kind: 'tenantField', id: defId.platforms },
      {
        tenantFieldOrder: [optId.linux, optId.mac],
        tenantOptionNames: new Map([
          [optId.linux, 'First'],
          [optId.mac, 'Second'],
        ]),
      },
    );
    expect(lanes.map((lane) => [lane.title, lane.issues.length])).toEqual([
      ['First', 1],
      ['Second', 1],
      ['No selection', 1],
    ]);
  });
});

describe('board field swimlanes', () => {
  it('reads the lane values under the field name, not the field id', () => {
    const tagged = issue(1n, 'a', {
      fields: { Areas: { value: { case: 'multiSelect', value: { values: ['ui', 'api'] } } } },
    });
    const keyedById = issue(2n, 'b', {
      fields: { 'field-1': { value: { case: 'multiSelect', value: { values: ['ui'] } } } },
    });
    const lanes = groupLanes(
      [tagged, keyedById],
      { kind: 'boardField', id: 'field-1' },
      { boardFieldName: 'Areas', boardFieldOrder: ['api', 'ui'] },
    );
    expect(lanes.map((lane) => [lane.title, lane.issues.map((item) => item.title)])).toEqual([
      ['api', ['a']],
      ['ui', ['a']],
      ['No selection', ['b']],
    ]);
  });
});

describe('presentation', () => {
  it('round trips the swimlane, hidden steps and card fields', () => {
    const options = {
      hiddenStepIds: ['s1'],
      hiddenStatuses: [board.IssueStatus.DONE],
      swimlane: { kind: 'boardField', id: 'f1' } as const,
      showLabels: false,
      showAssignees: true,
      showMilestone: false,
      showIssueType: true,
    };
    expect(optionsOf(presentationOf(options))).toEqual(options);
    expect(optionsOf(undefined).showLabels).toBe(true);
  });
});

it('groups issues by type with untyped issues last', () => {
  const lanes = groupLanes([issue(1n, 'Unsorted'), issue(2n, 'Crash', { issueType: 'Bug' })], { kind: 'issueType' });
  expect(lanes.map((lane) => lane.issues.map((item) => item.title))).toEqual([['Crash'], ['Unsorted']]);
});

describe('validDate', () => {
  it.each(['2026-12-31', '2024-02-29', '0001-01-01'])('accepts the calendar day %s', (text) => {
    expect(validDate(text)).toBe(true);
  });

  it.each(['2026-13-40', '2026-02-29', '2026-04-31', '2026-00-10', '2026-1-01', '2026-12-31T00:00', 'next week'])(
    'rejects %s',
    (text) => {
      expect(validDate(text)).toBe(false);
    },
  );
});
