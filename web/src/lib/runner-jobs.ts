/*
 * The job names the machine runners accept, read from Monitor/Runners (each runner's `jobNames` is the allow-list in
 * its worker.toml). The pipeline editor offers them in the Job field and in the palette's Jobs group.
 */
import { useEffect, useState } from 'react';
import { api } from '@/lib/api';
import type { Runner } from '@/components/flow/types';

export type RunnerJob = {
    name: string;
    /** runners that take it */
    runners: string[];
    /** labels of the first runner that takes it (fills `runs_on`) */
    labels: string[];
    /** queues of the first runner that takes it (the first fills `queue`) */
    queues: string[];
};

/** One entry per job name, runners merged; sorted by name */
export function jobsOf(runners: Runner[]): RunnerJob[] {
    const byName = new Map<string, RunnerJob>();

    for (const r of runners) {
        for (const name of r.jobNames ?? []) {
            const found = byName.get(name);

            if (found) {
                if (!found.runners.includes(r.name)) {
                    found.runners.push(r.name);
                }

                continue;
            }

            byName.set(name, {
                name,
                runners: [r.name],
                labels: [...(r.labels ?? [])],
                queues: [...(r.queues ?? [])],
            });
        }
    }

    return [...byName.values()].sort((a, b) => a.name.localeCompare(b.name));
}

export type RunnerJobs =
    | { status: 'loading'; jobs: RunnerJob[] }
    | { status: 'ready'; jobs: RunnerJob[] }
    | { status: 'error'; jobs: RunnerJob[]; message: string };

const NONE: RunnerJob[] = [];
let kept: { at: number; jobs: RunnerJob[] } | null = null;
const KEEP_MS = 60_000;

async function load(): Promise<RunnerJob[]> {
    if (kept && Date.now() - kept.at < KEEP_MS) {
        return kept.jobs;
    }

    const all: Runner[] = [];
    let after = '';

    // a fleet is a handful of runners; three pages of 100 is far more than there will be
    for (let i = 0; i < 3; i++) {
        const answer = await api<{ runners?: Runner[]; page?: { next?: string } }>('Monitor/Runners', {
            page: after === '' ? { size: 100 } : { size: 100, after },
        });

        all.push(...(answer.runners ?? []));
        after = String(answer.page?.next ?? '');

        if (after === '') {
            break;
        }
    }

    const jobs = jobsOf(all);
    kept = { at: Date.now(), jobs };

    return jobs;
}

/** The runners' job names, loaded once per minute; `retry` asks again */
export function useRunnerJobs(enabled = true): RunnerJobs & { retry: () => void } {
    const [state, setState] = useState<RunnerJobs>({ status: 'loading', jobs: NONE });
    const [tick, setTick] = useState(0);

    useEffect(() => {
        if (!enabled) {
            return;
        }

        let live = true;

        if (tick > 0) {
            kept = null;
        }

        load().then(
            (jobs) => live && setState({ status: 'ready', jobs }),
            (e: unknown) =>
                live &&
                setState({
                    status: 'error',
                    jobs: NONE,
                    message: e instanceof Error ? e.message : 'Flow can’t be reached.',
                }),
        );

        return () => {
            live = false;
        };
    }, [enabled, tick]);

    return { ...state, retry: () => setTick((t) => t + 1) };
}
