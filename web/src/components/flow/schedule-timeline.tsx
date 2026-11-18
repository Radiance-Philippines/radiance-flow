/*
 * The Schedules page's moving timeline (owner, 2026-11-18, "yung gumagalaw and may dots ng job"): one row per schedule,
 * now fixed at the centre, the axis sliding left as time passes, a dot per run.
 *
 * Past runs are Flow's own records (Schedules/History). Next runs are the cron read in the browser (lib/cron.ts) plus
 * the server's own `nextAt`, so a cron this browser can't read still shows its next run. The data is read again when
 * Flow says something changed (the page's live line, or its poll while the socket is down: both end in router.reload)
 * and once a minute regardless; the axis itself moves every second, which is only a redraw.
 */
import { CalendarClock, ChevronDown, Plus } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { Timeline, toneClass } from '@/components/flow/timeline';
import type { TimelineItem, TimelineRow, TimelineTone } from '@/components/flow/timeline';
import { Unavailable } from '@/components/flow/flow-ui';
import type { FlowError, Fire, Schedule } from '@/components/flow/types';
import { num } from '@/components/flow/types';
import { Button } from '@/components/ui/button';
import { useMedia } from '@/hooks/use-media';
import { api } from '@/lib/api';
import { occurrences, parseCron } from '@/lib/cron';
import { failure } from '@/lib/page-data';
import { onReload } from '@/lib/router';
import flow from '@/lib/routes';
import { cn } from '@/lib/utils';

export type RunStatus = 'ran' | 'running' | 'due' | 'failed' | 'missed' | 'skipped' | 'pending';

export const STATUS: Record<RunStatus, { label: string; tone: TimelineTone; text: string }> = {
    ran: { label: 'Ran', tone: 'ok', text: 'text-green-700 dark:text-green-400' },
    running: { label: 'Running', tone: 'accent', text: 'text-sky-700 dark:text-sky-400' },
    due: { label: 'Due now', tone: 'accent', text: 'text-sky-700 dark:text-sky-400' },
    failed: { label: 'Failed', tone: 'error', text: 'text-red-600 dark:text-red-400' },
    missed: { label: 'Missed', tone: 'warn', text: 'text-amber-700 dark:text-amber-400' },
    skipped: { label: 'Skipped', tone: 'muted', text: 'text-muted-foreground' },
    pending: { label: 'Upcoming', tone: 'idle', text: 'text-muted-foreground' },
};

/** The window ladder, in SECONDS: each notch is a span someone would ask for */
export const WINDOWS = [15, 30, 60, 300, 900, 1800, 3600, 21600, 43200, 86400];
export const DEFAULT_WINDOW = 900;
/** On a phone the default keeps a minute's dots a finger apart */
export const PHONE_WINDOW = 300;
/** Rows drawn first, and added by each Show more */
export const PAGE_ROWS = 25;

/** Seconds → "15 s", "15 min", "6 h", "24 h" */
export function span(seconds: number): string {
    if (seconds < 60) return `${seconds} s`;
    if (seconds < 3600) return `${seconds / 60} min`;

    return `${seconds / 3600} h`;
}

/** 95000 → "2 min" */
export function length(ms: number): string {
    const s = Math.round(Math.abs(ms) / 1000);

    return s < 90 ? `${s} s` : s < 5400 ? `${Math.round(s / 60)} min` : s < 172800 ? `${Math.round(s / 3600)} h` : `${Math.round(s / 86400)} days`;
}

/** "in 3 min" / "2 min ago" */
export function relative(deltaMs: number): string {
    const text = length(deltaMs);

    if (Math.abs(deltaMs) < 2000) return 'now';

    return deltaMs >= 0 ? `in ${text}` : `${text} ago`;
}

const stateOf = (state?: string): string =>
    (state ?? '')
        .replace(/^[A-Z]+_STATE_/, '')
        .toLowerCase();

/** What a fire is to the eye: its outcome first, then how the job or run it started is doing */
export function fireStatus(f: Fire): RunStatus {
    const outcome = f.outcome ?? '';
    const state = stateOf(f.state);

    if (outcome === 'missed') return 'missed';
    if (outcome.startsWith('skipped') || state === 'cancelled') return 'skipped';
    if (['running', 'retrying'].includes(state)) return 'running';
    if (['pending', 'queued', 'waiting', 'waiting_approval'].includes(state)) return 'due';
    if (outcome === 'failed' || ['failed', 'lost', 'timed_out', 'rejected'].includes(state)) return 'failed';

    return 'ran';
}

export type Data = { schedules: Schedule[]; fires: Record<string, Fire[]>; at: number };

const clockTime = (at: number): string =>
    new Date(at).toLocaleString('en-US', {
        weekday: 'short',
        hour: 'numeric',
        minute: '2-digit',
        second: '2-digit',
        hour12: true,
        timeZone: 'Asia/Manila',
    });

/** Each schedule's upcoming times from its cron: computed when the data lands, filtered every second */
export function upcomingOf(data: Data, windowS: number): Record<string, number[]> {
    const out: Record<string, number[]> = {};

    for (const s of data.schedules) {
        if (s.enabled !== true || !s.cron) {
            continue;
        }

        const cron = parseCron(s.cron);
        const list = cron
            ? occurrences(cron, s.timezone || 'Asia/Manila', data.at - 2000, data.at + windowS * 1000 + 120_000, 1500)
            : [];
        const next = num(s.nextAt);

        // the server's own next run, always: it covers a cron this browser can't read
        if (next > data.at && !list.some((t) => Math.abs(t - next) < 1500)) {
            list.push(next);
            list.sort((a, b) => a - b);
        }

        out[s.name] = list;
    }

    return out;
}

/** The rows for the chart at `now`: records in the window, then what the cron says is next */
export function buildRows(
    data: Data,
    upcoming: Record<string, number[]>,
    now: number,
    windowS: number,
    limit = Infinity,
): TimelineRow[] {
    const start = now - windowS * 1000;
    const end = now + windowS * 1000;

    return data.schedules.slice(0, limit).map((s) => {
        const items: TimelineItem[] = [];
        const dues: number[] = [];
        const make = (id: string, at: number, status: RunStatus, f?: Fire) => {
            const ref = f?.ref ?? '';
            const target = s.pipeline ? 'run' : 'job';
            const meta = STATUS[status];

            items.push({
                id,
                at,
                tone: meta.tone,
                label: `${s.name}, ${meta.label.toLowerCase()}, ${relative(at - now)}`,
                href: ref ? (s.pipeline ? flow.pipelines.runs.show.url({ id: ref }) : flow.jobs.show.url({ id: ref })) : undefined,
                hrefLabel: ref ? `Open ${target}` : undefined,
                detail: (
                    <>
                        <span className="font-medium [overflow-wrap:anywhere]">{s.name}</span>
                        <span className="text-muted-foreground [overflow-wrap:anywhere]">
                            {s.enabled !== true ? 'Off · ' : ''}
                            {s.human || `${s.cron} · ${s.timezone || 'Asia/Manila'}`}
                        </span>
                        <span className={cn('flex items-center gap-1.5', meta.text)}>
                            <span className={cn('size-2 shrink-0 rounded-full', toneClass(meta.tone))} />
                            {meta.label}
                            {f?.outcome === 'manual' && <span className="text-muted-foreground">· run now</span>}
                            {f?.outcome === 'caught-up' && <span className="text-muted-foreground">· caught up</span>}
                        </span>
                        <span className="tabular-nums">
                            {clockTime(at)} · {relative(at - now)}
                        </span>
                        {status === 'running' && num(f?.firedAt) > 0 && (
                            <span className="text-muted-foreground tabular-nums">running for {length(now - num(f?.firedAt))}</span>
                        )}
                        {status === 'ran' || status === 'failed' ? (
                            <span className="text-muted-foreground tabular-nums">
                                {num(f?.firedAt) - num(f?.dueAt) > 1500
                                    ? `started ${length(num(f?.firedAt) - num(f?.dueAt))} late`
                                    : 'started on time'}
                            </span>
                        ) : null}
                    </>
                ),
            });
        };

        for (const f of data.fires[s.name] ?? []) {
            const at = num(f.dueAt) || num(f.firedAt);

            if (at < start || at > end) {
                continue;
            }

            dues.push(at);
            make(`${s.name}@${at}:${f.ref ?? ''}`, at, fireStatus(f), f);
        }

        for (const at of upcoming[s.name] ?? []) {
            // covered by a record (or by the one just before this read: not on the books yet)
            if (at > end || at < start || at <= data.at - 2000 || dues.some((d) => Math.abs(d - at) < 1500)) {
                continue;
            }

            make(`${s.name}@${at}:next`, at, at <= now ? 'due' : 'pending');
        }

        items.sort((a, b) => a.at - b.at);

        return {
            id: s.name,
            label: s.name,
            sublabel: (
                <>
                    {s.enabled !== true && (
                        <span className="mb-0.5 block w-fit rounded-full bg-muted px-1.5 font-medium sm:me-1 sm:mb-0 sm:inline-block">
                            off
                        </span>
                    )}
                    {/* on a phone an off row says "off" and nothing else: the words are in the readout */}
                    <span className={s.enabled !== true ? 'hidden sm:inline' : undefined}>
                        {s.human || `${s.cron} · ${s.timezone || 'Asia/Manila'}`}
                    </span>
                </>
            ),
            items,
            dim: s.enabled !== true,
        };
    });
}

/** The schedules and their history, read again on a reload, on a change of window, and once a minute */
export function useScheduleData(windowS: number, limit: number): { data: Data | null; error: FlowError | null; loading: boolean } {
    const [data, setData] = useState<Data | null>(null);
    const [error, setError] = useState<FlowError | null>(null);
    const [loading, setLoading] = useState(true);
    const [tick, setTick] = useState(0);
    const run = useRef(0);

    useEffect(() => onReload(() => setTick((n) => n + 1)), []);
    useEffect(() => {
        const t = setInterval(() => setTick((n) => n + 1), 60_000);

        return () => clearInterval(t);
    }, []);

    useEffect(() => {
        const id = ++run.current;
        const from = Date.now() - windowS * 1000;

        void (async () => {
            try {
                const schedules: Schedule[] = [];
                let after = '';

                for (let page = 0; page < 5; page++) {
                    const answer = await api<{ schedules?: Schedule[]; page?: { next?: string } }>('Schedules/List', {
                        page: after ? { size: 200, after } : { size: 200 },
                    });

                    schedules.push(...(answer.schedules ?? []));
                    after = answer.page?.next ?? '';

                    if (!after) break;
                }

                const fires: Record<string, Fire[]> = {};

                await Promise.all(
                    schedules.slice(0, limit).map(async (s) => {
                        const all: Fire[] = [];
                        let cursor = '';

                        // newest first: read back until the window's start (or 1500 records, or the end)
                        for (let page = 0; page < 3; page++) {
                            const answer = await api<{ fires?: Fire[]; page?: { next?: string } }>('Schedules/History', {
                                name: s.name,
                                page: cursor ? { size: 500, after: cursor } : { size: 500 },
                            });
                            const got = answer.fires ?? [];

                            all.push(...got);
                            cursor = answer.page?.next ?? '';

                            const oldest = got.length > 0 ? num(got[got.length - 1].dueAt) || num(got[got.length - 1].firedAt) : 0;

                            if (!cursor || oldest < from) break;
                        }

                        fires[s.name] = all;
                    }),
                );

                if (id === run.current) {
                    setData({ schedules, fires, at: Date.now() });
                    setError(null);
                    setLoading(false);
                }
            } catch (e) {
                if (id === run.current) {
                    setError(failure(e));
                    setLoading(false);
                }
            }
        })();
    }, [windowS, limit, tick]);

    return { data, error, loading };
}

/** The axis moves every second; with reduced motion it only moves when the data is read again */
function useNow(still: boolean, since: number | undefined): number {
    const [now, setNow] = useState(() => Date.now());

    useEffect(() => {
        if (still) {
            setNow(since ?? Date.now());

            return;
        }

        setNow(Date.now());

        const t = setInterval(() => setNow(Date.now()), 1000);

        return () => clearInterval(t);
    }, [still, since]);

    return now;
}

export function Legend() {
    return (
        <ul
            data-testid="chart-legend"
            aria-label="What the dots mean"
            className="flex flex-wrap items-center gap-x-4 gap-y-1.5 text-xs text-muted-foreground"
        >
            {(Object.keys(STATUS) as RunStatus[]).map((key) => (
                <li key={key} className="flex items-center gap-1.5">
                    <span className={cn('size-2.5 rounded-full', toneClass(STATUS[key].tone))} />
                    {STATUS[key].label}
                </li>
            ))}
        </ul>
    );
}

export function ScheduleTimeline({
    windowS,
    limit,
    onMore,
    onNew,
    canChange,
}: {
    windowS: number;
    /** how many schedules (rows) are drawn; the rest wait behind "Show more" */
    limit: number;
    onMore: () => void;
    onNew: () => void;
    canChange: boolean;
}) {
    const { data, error, loading } = useScheduleData(windowS, limit);
    const still = useMedia('(prefers-reduced-motion: reduce)');
    const now = useNow(still, data?.at);
    const upcoming = useMemo(() => (data ? upcomingOf(data, windowS) : {}), [data, windowS]);
    const rows = useMemo(() => (data ? buildRows(data, upcoming, now, windowS, limit) : []), [data, upcoming, now, windowS, limit]);

    if (error && !data) {
        return <Unavailable answer={error} />;
    }

    if (loading && !data) {
        return <div className="h-48 animate-pulse rounded-xl bg-muted/50" data-testid="timeline-loading" />;
    }

    if (!data || data.schedules.length === 0) {
        return (
            <div className="flex flex-col items-center gap-2 rounded-xl border px-4 py-12 text-center text-sm text-muted-foreground">
                <CalendarClock className="size-8" />
                <p className="font-medium text-foreground">No schedules yet</p>
                <p>Press New schedule to run a job or pipeline on a cron.</p>
                {canChange && (
                    <Button variant="outline" size="sm" className="mt-1" onClick={onNew}>
                        <Plus className="size-4" /> New schedule
                    </Button>
                )}
            </div>
        );
    }

    const total = rows.reduce((n, r) => n + r.items.length, 0);

    return (
        <div className="flex flex-col gap-3" data-testid="schedule-timeline-view">
            <div className="rounded-xl border p-3">
                <Timeline
                    rows={rows}
                    start={now - windowS * 1000}
                    end={now + windowS * 1000}
                    now={now}
                    data-testid="schedule-timeline"
                />
            </div>
            {total === 0 && (
                <p className="text-sm text-muted-foreground" data-testid="timeline-no-runs">
                    No runs within ±{span(windowS)} of now. Widen the window to see more.
                </p>
            )}
            <Legend />
            {data.schedules.length > limit && (
                <div className="flex flex-wrap items-center justify-between gap-2 text-sm text-muted-foreground" data-testid="timeline-more">
                    <span>
                        Showing {Math.min(limit, data.schedules.length)} of {data.schedules.length} schedules
                    </span>
                    <Button variant="outline" size="sm" onClick={onMore}>
                        <ChevronDown className="size-4" /> Show {Math.min(PAGE_ROWS, data.schedules.length - limit)} more
                    </Button>
                </div>
            )}
        </div>
    );
}
