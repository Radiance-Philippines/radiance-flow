/*
 * What an alert is about. Flow writes `subject` per kind (crates/core: notices.rs, pipeline.rs, schedules.rs, runners.rs):
 *
 *   job.failed        the job's name; the message ends "… failed for good (job <id>): <error>" → that job's detail
 *   queue.wait        the queue's name                                                       → Overview's queues, that row marked
 *   runner.offline    the runner's name (runner.pending, a registration waiting, the same)  → the runner's page
 *   schedule.missed   the schedule's name                                                    → its history
 *   approval.waiting  "<pipeline>#<run number> <step>"                                       → the run
 *
 * A subject that no longer points at anything (a runner removed, a run deleted) gives null: the page shows plain text.
 */
import {
    BellRing,
    CalendarX,
    Cpu,
    Hourglass,
    UserCheck,
    WifiOff,
    XCircle,
} from 'lucide-react';
import type { ComponentType } from 'react';
import type { Alert } from '@/components/flow/types';
import { num } from '@/components/flow/types';
import { api } from '@/lib/api';
import { when } from '@/components/radiance';
import { flow } from '@/lib/routes';

type Icon = ComponentType<{ className?: string }>;

export const ALERT_KINDS: { value: string; label: string; icon: Icon }[] = [
    { value: 'job.failed', label: 'Job failed', icon: XCircle },
    { value: 'queue.wait', label: 'Queue wait', icon: Hourglass },
    { value: 'runner.offline', label: 'Runner offline', icon: WifiOff },
    { value: 'runner.pending', label: 'Runner waiting for approval', icon: Cpu },
    { value: 'schedule.missed', label: 'Schedule missed', icon: CalendarX },
    { value: 'approval.waiting', label: 'Approval waiting', icon: UserCheck },
];

/** The icon and the plain name of a kind (an unknown kind keeps its own text) */
export function kindOf(kind?: string): { label: string; icon: Icon } {
    return ALERT_KINDS.find((k) => k.value === kind) ?? { label: kind || 'Alert', icon: BellRing };
}

/** Overview's address carries the queue to mark: `/?queue=<name>#queues` */
export const QUEUE_PARAM = 'queue';

export type Target = { label: string; href: string };

const JOB_ID = /\(job ([0-9A-Za-z]{26})\)/;
const APPROVAL = /^(.+)#(\d+) (.+)$/;

/** Where `job.failed` points, from the alert alone (no call) */
export function jobTarget(a: Alert): Target | null {
    const name = a.subject ?? '';
    const id = JOB_ID.exec(a.message ?? '')?.[1];

    if (id) {
        return { label: `Open job ${name || id}`, href: flow.jobs.show.url({ id }) };
    }

    return name === ''
        ? null
        : { label: `Failed jobs named ${name}`, href: flow.jobs.index.url({ query: { state: 'failed', q: name } }) };
}

/** `<pipeline>#<number> <step>` */
export function approvalParts(subject: string): { pipeline: string; number: number; step: string } | null {
    const m = APPROVAL.exec(subject);

    return m ? { pipeline: m[1], number: Number(m[2]), step: m[3] } : null;
}

type Call = (method: `${string}/${string}`, body: Record<string, unknown>) => Promise<Record<string, unknown>>;

/** The page the alert is about, or null when its subject can't be resolved (shown as plain text) */
export async function resolveTarget(a: Alert, call: Call = api as Call): Promise<Target | null> {
    const subject = a.subject ?? '';

    try {
        switch (a.kind) {
            case 'job.failed':
                return jobTarget(a);
            case 'queue.wait':
                return subject === ''
                    ? null
                    : { label: `Open queue ${subject}`, href: `${flow.overview.url({ query: { [QUEUE_PARAM]: subject } })}#queues` };
            case 'schedule.missed':
                return subject === ''
                    ? null
                    : { label: `Open schedule ${subject} and its history`, href: flow.schedules.index.url({ query: { history: subject } }) };
            case 'runner.offline':
            case 'runner.pending': {
                const found = await call('Monitor/Runners', { search: subject, page: { size: 100 } });
                const runner = ((found.runners ?? []) as { id: string; name: string }[]).find((r) => r.name === subject);

                return runner ? { label: `Open runner ${subject}`, href: flow.runners.show.url({ id: runner.id }) } : null;
            }
            case 'approval.waiting': {
                const p = approvalParts(subject);

                if (!p) {
                    return null;
                }

                const found = await call('Pipelines/ListRuns', { pipeline: p.pipeline, page: { size: 100 } });
                const run = ((found.runs ?? []) as { id: string; number?: string | number }[]).find((r) => num(r.number) === p.number);

                return run ? { label: `Open run ${p.pipeline} #${p.number} to approve ${p.step}`, href: flow.pipelines.runs.show.url({ id: run.id }) } : null;
            }
            default:
                return null;
        }
    } catch {
        return null;
    }
}

const ZONED = /\bat (\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2}) \(([A-Za-z_]+(?:\/[A-Za-z_+-]+)*)\)/g;
const MANILA = 'Asia/Manila';

/** How far `tz` is ahead of UTC at the instant `ms` */
function offsetMs(ms: number, tz: string): number {
    const parts = new Intl.DateTimeFormat('en-US', {
        timeZone: tz,
        hourCycle: 'h23',
        year: 'numeric',
        month: '2-digit',
        day: '2-digit',
        hour: '2-digit',
        minute: '2-digit',
        second: '2-digit',
    }).formatToParts(new Date(ms));
    const get = (t: string) => Number(parts.find((p) => p.type === t)?.value ?? 0);

    return Date.UTC(get('year'), get('month') - 1, get('day'), get('hour'), get('minute'), get('second')) - Math.floor(ms / 1000) * 1000;
}

/** The instant when a wall clock in `tz` read y-m-d h:mi */
export function zonedMs(y: number, mo: number, d: number, h: number, mi: number, tz: string): number {
    const guess = Date.UTC(y, mo - 1, d, h, mi);
    const first = guess - offsetMs(guess, tz);

    return guess - offsetMs(first, tz);
}

const EPOCH_MS = /\b\d{13}\b/g;
const EPOCH_S_AFTER_AT = /\bat (\d{10})\b/g;
const JOB_REF = /\s*\(job [0-9A-Za-z]{26}\)/g;

/**
 * An alert's message in plain English: a raw epoch number becomes a time ("Tue 17 Nov 2:00 AM"), and a raw job id is left
 * out (the message already starts with the job's name, and the alert's link opens the job). Old alerts, written before
 * Flow wrote the time itself, read the same as new ones.
 */
export function plainMessage(message?: string): string {
    return (message ?? '')
        .replace(ZONED, (whole, y: string, mo: string, d: string, h: string, mi: string, tz: string) => {
            try {
                const at = when(zonedMs(Number(y), Number(mo), Number(d), Number(h), Number(mi), tz) / 1000);

                return `at ${at}${tz === MANILA ? '' : ` (${tz})`}`;
            } catch {
                return whole;
            }
        })
        .replace(EPOCH_MS, (n) => when(Number(n) / 1000))
        .replace(EPOCH_S_AFTER_AT, (_, n: string) => `at ${when(Number(n))}`)
        .replace(JOB_REF, '');
}
