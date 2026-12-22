// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { decideHandover, type Arrival, type PaneFacts } from '../src/lib/handover';

const basePane: PaneFacts = {
  view: 'stage',
  openId: 'exp-1',
  openSlug: 'gravity',
  inUse: false,
  casting: false,
  typing: false,
  followedInTurn: null,
};

const baseArrival: Arrival = {
  id: 'exp-2',
  slug: 'photosynthesis',
  version: 1,
  title: 'Photosynthesis',
  kind: 'lesson',
  fromTurn: true,
};

describe('decideHandover', () => {
  it('what is in use is never replaced', () => {
    const cases: Array<[string, Partial<PaneFacts>, Partial<Arrival>, 'follow' | 'hold']> = [
      ['idle Library', { view: 'library', openId: null, openSlug: null }, {}, 'follow'],
      ['draft page', { view: 'draft', openId: null, openSlug: null }, {}, 'follow'],
      ['concept graph', { view: 'graph', openId: null, openSlug: null }, {}, 'follow'],
      ['living sheet', { view: 'sheet', openId: null, openSlug: null }, {}, 'follow'],
      ['untouched lesson and own turn', { view: 'stage', inUse: false }, { fromTurn: true }, 'follow'],
      ['untouched lesson and outside agent', { view: 'stage', inUse: false }, { fromTurn: false }, 'hold'],
      ['touched lesson (mid-quiz)', { view: 'stage', inUse: true }, { fromTurn: true }, 'hold'],
      ['narration started', { view: 'stage', inUse: true }, { fromTurn: true }, 'hold'],
      ['casting', { view: 'library', openId: null, openSlug: null, casting: true }, { fromTurn: true }, 'hold'],
      ['cast view', { view: 'cast', openId: null, openSlug: null }, { fromTurn: true }, 'hold'],
      ['review', { view: 'review', openId: null, openSlug: null }, { fromTurn: true }, 'hold'],
      ['source', { view: 'source', openId: 'exp-1', openSlug: 'gravity' }, { fromTurn: true }, 'hold'],
      ['typing in pane', { view: 'library', openId: null, openSlug: null, typing: true }, { fromTurn: true }, 'hold'],
      ['second artifact of one turn', { view: 'stage', inUse: false, followedInTurn: 'exp-1' }, { fromTurn: true }, 'hold'],
      ['newer version of an untouched lesson', { view: 'stage', inUse: false }, { id: 'exp-1', slug: 'gravity', version: 2, fromTurn: false }, 'follow'],
      ['newer version of a touched lesson', { view: 'stage', inUse: true }, { id: 'exp-1', slug: 'gravity', version: 2, fromTurn: true }, 'hold'],
    ];

    for (const [label, paneDelta, arrivalDelta, expected] of cases) {
      expect(
        decideHandover({ ...basePane, ...paneDelta }, { ...baseArrival, ...arrivalDelta }),
        label,
      ).toBe(expected);
    }
  });
});
