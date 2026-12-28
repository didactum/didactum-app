// @vitest-environment jsdom
import { describe, expect, it } from 'vitest';
import { registerStageElement, DidactumStage } from '../src/stage.js';

const spec = (answer: number) => ({
  title: 'A linear map of the plane',
  derive: ['The columns of A are where e₁ and e₂ land.'],
  steps: [
    { operation: 'Read the columns', explanation: 'e₁ lands on (2, 1).', matrixSnapshots: [{ name: 'A', matrix: [[2, 1], [1, 2]] }], residualError: 0 },
  ],
  view: { kind: 'chain', maps: [{ label: 'Start', m: [1, 0, 0, 1] }] },
  check: { ask: 'What number is every area multiplied by?', answer, tolerance: 0.01, why: `It is ${answer}.` },
});

// jsdom has no canvas; the lab draws nothing there.
HTMLCanvasElement.prototype.getContext = () => null;

describe('math lab on the Stage', () => {
  it('draws the compiled lab, marks an answer, and redraws when the problem changes', () => {
    registerStageElement();
    const stage = new DidactumStage();
    document.body.append(stage);
    const embed = (answer: number, seq: number) =>
      stage.applyDelta({
        stageId: 'lab',
        seq,
        ir: 1,
        frame: '',
        ops: [{ op: 'embed', id: 'p/lab', tag: 'didactum-math-lab', json: spec(answer) }],
      });

    embed(3, 1);
    const answer = (value: string) => {
      const lab = stage.querySelector('didactum-math-lab')!;
      lab.querySelector<HTMLInputElement>('.ml-check input')!.value = value;
      lab.querySelector('form')!.dispatchEvent(new Event('submit', { cancelable: true }));
      return lab.querySelector('.ml-feedback')!.textContent;
    };
    expect(stage.querySelectorAll('didactum-math-lab [role="tab"]')).toHaveLength(4);
    expect(stage.querySelector('.ml-matrices td')!.textContent).toBe('2');
    expect(answer('5')).not.toContain('It is 3.');
    expect(answer('3')).toContain('It is 3.');

    embed(8, 2);
    expect(stage.querySelectorAll('didactum-math-lab')).toHaveLength(1);
    expect(answer('8')).toContain('It is 8.');
    stage.remove();
  });
});
