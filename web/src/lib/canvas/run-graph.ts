/*
 * The run view's graph: one node per step of the pipeline. A matrix step has one StepRun per combination (key
 * `snapshot[shop=a]`, step `snapshot`) beside its placeholder; those collapse into the node as a count.
 */
import type { StepRun } from '@/components/flow/types';

export type RunNode = {
    /** the step id */
    id: string;
    needs: string[];
    /** the node's own state: the placeholder's, or what its children add up to */
    state: string;
    /** the StepRun a click opens (a matrix node: the child that needs attention, else the first) */
    key: string;
    children: StepRun[];
    /** per state name (SUCCEEDED …): how many of the children are in it */
    counts: Record<string, number>;
    startedAt: number;
    finishedAt: number;
    approval: boolean;
};

const key = (s?: string): string => (s ?? '').replace(/^[A-Z]+_STATE_/, '');
const n = (v: unknown): number => Number(v ?? 0) || 0;

/** The state of a group from its children: the one that needs a person first, then the ones in flight */
export function rollUp(states: string[], own: string): string {
    if (states.length === 0) {
        return own;
    }

    for (const s of [
        'FAILED',
        'WAITING_APPROVAL',
        'RUNNING',
        'QUEUED',
    ]) {
        if (states.includes(s)) {
            return s;
        }
    }

    if (states.every((s) => s === 'SUCCEEDED')) {
        return 'SUCCEEDED';
    }

    if (states.every((s) => s === 'SKIPPED' || s === 'SUCCEEDED')) {
        return states.includes('SUCCEEDED') ? 'SUCCEEDED' : 'SKIPPED';
    }

    if (states.includes('CANCELLED')) {
        return 'CANCELLED';
    }

    return own;
}

export function runNodes(steps: StepRun[]): RunNode[] {
    const groups = new Map<string, StepRun[]>();

    for (const s of steps) {
        const id = s.step || s.key;
        groups.set(id, [...(groups.get(id) ?? []), s]);
    }

    return [...groups].map(([id, all]) => {
        const holder = all.find((s) => s.key === id) ?? all[0];
        const kids = all.filter((s) => s.key !== id);
        const own = key(holder.state);
        const states = kids.map((s) => key(s.state));
        const counts: Record<string, number> = {};

        for (const s of states) {
            counts[s] = (counts[s] ?? 0) + 1;
        }

        const timed = (kids.length > 0 ? kids : [holder]).filter(
            (s) => n(s.startedAt) > 0,
        );
        const started = timed.length
            ? Math.min(...timed.map((s) => n(s.startedAt)))
            : 0;
        const running = timed.some((s) => n(s.finishedAt) === 0);
        const finished =
            timed.length && !running
                ? Math.max(...timed.map((s) => n(s.finishedAt)))
                : 0;
        const attention =
            kids.find((s) => ['FAILED', 'WAITING_APPROVAL', 'RUNNING'].includes(key(s.state))) ??
            kids[0];

        return {
            id,
            needs: holder.needs ?? [],
            state: rollUp(states, own),
            key: attention?.key ?? holder.key,
            children: kids,
            counts,
            startedAt: started,
            finishedAt: finished,
            approval:
                key(holder.state) === 'WAITING_APPROVAL' ||
                Boolean(holder.approvedBy),
        };
    });
}

/** "3 of 5 done · 1 failed" for a matrix node */
export function countLine(node: RunNode): string {
    const total = Object.values(node.counts).reduce((a, b) => a + b, 0);

    if (total === 0) {
        return '';
    }

    const done = node.counts.SUCCEEDED ?? 0;
    const bits = [`${done} of ${total} done`];

    for (const [k, label] of [
        ['FAILED', 'failed'],
        ['RUNNING', 'running'],
        ['WAITING_APPROVAL', 'waiting'],
    ] as const) {
        if (node.counts[k]) {
            bits.push(`${node.counts[k]} ${label}`);
        }
    }

    return bits.join(' · ');
}
