import { describe, expect, it } from 'vitest';
import { addStep, type NewStep, parseSteps } from '@/lib/canvas/yaml-graph';
import { jobsOf } from '@/lib/runner-jobs';

describe('runner jobs', () => {
    it('merges the job names of the runners, with their labels and queues', () => {
        const jobs = jobsOf([
            { id: '1', name: 'ribs02-a', labels: ['ribs02', 'linux'], queues: ['ribs'], jobNames: ['posv3.snapshot', 'posv3.build'] },
            { id: '2', name: 'ribs02-b', labels: ['ribs02'], queues: ['ribs'], jobNames: ['posv3.build'] },
            { id: '3', name: 'https-site', jobNames: [] },
        ]);

        expect(jobs.map((j) => j.name)).toEqual(['posv3.build', 'posv3.snapshot']);
        expect(jobs[0].runners).toEqual(['ribs02-a', 'ribs02-b']);
        expect(jobs[0].labels).toEqual(['ribs02', 'linux']);
        expect(jobs[1].queues).toEqual(['ribs']);
    });

    it('a palette job becomes a job step with its queue, runs_on and an id from the last part of the name', () => {
        const start = 'name: x\nsteps:\n  snapshot:\n    job: other\n';
        const spec: NewStep = { type: 'job', job: 'posv3.snapshot', queue: 'ribs', runsOn: ['ribs02'] };
        const first = addStep(start, spec);

        expect(first.id).toBe('snapshot-2');

        const step = parseSteps(first.yaml);
        const made = step.ok ? step.steps.find((s) => s.id === 'snapshot-2') : undefined;

        expect(made).toMatchObject({ kind: 'job', job: 'posv3.snapshot', queue: 'ribs', runsOn: ['ribs02'] });
    });
});
