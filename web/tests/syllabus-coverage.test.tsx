// @vitest-environment jsdom
// Critical path: uncovered syllabus units surface as launchable targets in Library and Concept Graph.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const call = vi.hoisted(() => vi.fn());
vi.mock('../src/api', () => ({
  call,
  errorText: (e: unknown) => String(e),
  subscribeEvents: () => () => {},
}));

import { withUncoveredUnits } from '../src/components/ConceptGraph';
import { LibraryView } from '../src/components/LibraryView';
import { setLocale } from '../src/i18n';
import type { ExplainerSummary, Subject, SyllabusCoverage } from '../src/types';

const coverage: SyllabusCoverage = {
  syllabusId: 'x',
  syllabusName: 'Standard Syllabus',
  unitCount: 3,
  coveredCount: 1,
  subjects: [
    {
      name: 'Physics',
      lessonCount: 1,
      avgMastery: 0.4,
      dueCards: 0,
      units: [
        { name: 'Waves', lessonCount: 1, avgMastery: 0.4, dueCards: 0 },
        { name: 'Optics', lessonCount: 0, avgMastery: 0, dueCards: 0 },
        { name: 'Optics & Light', lessonCount: 0, avgMastery: 0, dueCards: 0 },
      ],
      uncovered: ['Optics', 'Optics & Light'],
    },
  ],
};

const lesson = {
  id: 'e1', slug: 'w', title: 'Waves', kind: 'lesson', difficulty: 'intermediate', summary: '',
  subjectId: 's1', subjectName: 'Physics', subjectColor: '#6EE7B7', topicId: null, topicName: null,
  tags: [], pinned: false, masteryScore: 0.4, currentVersion: 1, dueCards: 0, createdAt: 1, updatedAt: 1, lastStudiedAt: null,
} as ExplainerSummary;

let root: HTMLElement;
beforeEach(() => {
  setLocale('en');
  root = document.body.appendChild(document.createElement('div'));
  call.mockReset();
});
afterEach(() => {
  render(null, root);
  root.remove();
});

describe('syllabus coverage surfaces', () => {
  it('links each uncovered unit to a covered lesson of the same subject', () => {
    const graph = withUncoveredUnits({ nodes: [lesson], edges: [] }, coverage);
    expect(graph.nodes.map((n) => n.title)).toEqual(['Waves', 'Optics', 'Optics & Light']);
    expect(graph.edges.every((e) => e.sourceId === 'e1')).toBe(true);
    expect(withUncoveredUnits({ nodes: [], edges: [] }, coverage).nodes).toEqual([]);
  });

  it('starts a guided lesson from an uncovered unit in the subject view', async () => {
    call.mockImplementation(async (name: string) =>
      name === 'get_syllabus_coverage' ? coverage : name === 'list_explainers' ? [lesson] : name === 'list_open_misconceptions' || name === 'list_practice_candidates' ? [] : {},
    );
    const onStartLesson = vi.fn();
    const onSyllabus = vi.fn();
    const subjects = [{ id: 's1', slug: 'physics', name: 'Physics', color: '#6EE7B7', icon: 'book', sortOrder: 0, explainerCount: 1, topics: [] }] as unknown as Subject[];
    act(() => {
      render(
        <LibraryView
          filter={{ view: 'all', subjectId: 's1' }}
          subjects={subjects}
          revision={0}
          onFilter={() => {}}
          onOpen={() => {}}
          onReview={() => {}}
          onStartLesson={onStartLesson}
          onSyllabus={onSyllabus}
          tutorName="Tutor"
        />,
        root,
      );
    });
    await act(async () => void (await new Promise((r) => setTimeout(r, 120))));
    expect(root.textContent).toContain('Syllabus 1/3');
    expect(root.querySelectorAll('.library-head :is(button, select)').length).toBeLessThanOrEqual(9);
    await act(async () => void [...root.querySelectorAll('button')].find((b) => b.textContent === 'Syllabus 1/3')!.click());
    expect(onSyllabus).toHaveBeenCalled();
    const unit = [...root.querySelectorAll('.unit-launch button')].find((b) => b.textContent === 'Optics') as HTMLElement;
    await act(async () => void unit.click());
    expect(onStartLesson).toHaveBeenCalledWith('Teach me about Optics (Physics)');
  });
});
