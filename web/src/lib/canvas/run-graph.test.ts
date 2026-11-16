import { describe, expect, it } from 'vitest';
import type { StepRun } from '@/components/flow/types';
import { countLine, rollUp, runNodes } from './run-graph';

const s = (key: string, state: string, more: Partial<StepRun> = {}): StepRun => ({
    key,
    step: key.split('[')[0],
    state: `STEP_STATE_${state}`,
    ...more,
});

describe('run graph', () => {
    it('rolls children up: a failure first, then what is in flight, then all done', () => {
        expect(rollUp(['SUCCEEDED', 'FAILED', 'RUNNING'], 'RUNNING')).toBe('FAILED');
        expect(rollUp(['SUCCEEDED', 'RUNNING'], 'RUNNING')).toBe('RUNNING');
        expect(rollUp(['SUCCEEDED', 'WAITING_APPROVAL'], 'X')).toBe('WAITING_APPROVAL');
        expect(rollUp(['SUCCEEDED', 'SUCCEEDED'], 'RUNNING')).toBe('SUCCEEDED');
        expect(rollUp([], 'QUEUED')).toBe('QUEUED');
    });

    it('makes one node per step and one count for a matrix', () => {
        const nodes = runNodes([
            s('a', 'SUCCEEDED', { startedAt: '10', finishedAt: '20' }),
            s('m', 'RUNNING', { needs: ['a'] }),
            s('m[k=1]', 'SUCCEEDED', { needs: ['a'], startedAt: '20', finishedAt: '50' }),
            s('m[k=2]', 'SUCCEEDED', { needs: ['a'], startedAt: '25', finishedAt: '60' }),
            s('m[k=3]', 'RUNNING', { needs: ['a'], startedAt: '30' }),
        ]);

        expect(nodes.map((n) => n.id)).toEqual(['a', 'm']);
        const m = nodes[1];
        expect(m.needs).toEqual(['a']);
        expect(m.state).toBe('RUNNING');
        expect(m.counts).toEqual({ SUCCEEDED: 2, RUNNING: 1 });
        expect(m.children).toHaveLength(3);
        expect(m.key).toBe('m[k=3]');
        expect(m.startedAt).toBe(20);
        expect(m.finishedAt).toBe(0); // still running
        expect(countLine(m)).toBe('2 of 3 done · 1 running');
        expect(countLine(nodes[0])).toBe('');
    });

    it('measures a finished step from its start to its end', () => {
        const [a] = runNodes([s('a', 'SUCCEEDED', { startedAt: '1000', finishedAt: '4500' })]);
        expect([a.startedAt, a.finishedAt]).toEqual([1000, 4500]);
        expect(a.key).toBe('a');
    });
});
