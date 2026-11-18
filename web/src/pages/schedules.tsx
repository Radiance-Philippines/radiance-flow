import { router } from '@/lib/router';
import type { ColumnDef } from '@tanstack/react-table';
import {
    ArrowLeft,
    ArrowRight,
    CalendarClock,
    Check,
    Clock,
    GitCommitHorizontal,
    History,
    List,
    Pencil,
    Play,
    Plus,
    Trash2,
    X,
} from 'lucide-react';
import { useState } from 'react';
import { useSearchParams } from 'react-router';
import { DataTable } from '@/components/data-table';
import {
    ConfirmDialog,
    fAgo,
    FlowShell,
    fWhen,
    StateBadge,
    Unavailable,
    useFlowLive,
    useOwner,
} from '@/components/flow/flow-ui';
import type { Answer, Fire, Paged, Schedule } from '@/components/flow/types';
import { isError } from '@/components/flow/types';
import { DEFAULT_WINDOW, PAGE_ROWS, PHONE_WINDOW, ScheduleTimeline, WINDOWS, span } from '@/components/flow/schedule-timeline';
import { Field, FieldError, StepRail } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import {
    Select,
    SelectContent,
    SelectItem,
    SelectTrigger,
    SelectValue,
} from '@/components/ui/select';
import { Switch } from '@/components/ui/switch';
import { Textarea } from '@/components/ui/textarea';
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group';
import { useMedia } from '@/hooks/use-media';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { Link } from '@/components/link';
import { fireOutcome } from '@/lib/words';
import flow from '@/lib/routes';

type Form = {
    name: string;
    description: string;
    cron: string;
    timezone: string;
    target: 'job' | 'pipeline';
    jobName: string;
    queue: string;
    pipeline: string;
    params: string;
    overlap: 'skip' | 'queue' | 'allow';
    catchUp: 'none' | 'once';
    catchUpWindowS: string;
    jitterS: string;
    enabled: boolean;
};

const STEPS = ['When', 'What runs', 'Rules'];
const ZONES = [
    'Asia/Manila',
    'UTC',
    'Asia/Singapore',
    'Asia/Tokyo',
    'Europe/London',
    'America/New_York',
];

const blank = (): Form => ({
    name: '',
    description: '',
    cron: '0 2 * * *',
    timezone: 'Asia/Manila',
    target: 'job',
    jobName: '',
    queue: 'default',
    pipeline: '',
    params: '',
    overlap: 'skip',
    catchUp: 'none',
    catchUpWindowS: '',
    jitterS: '',
    enabled: true,
});

const fromSchedule = (s: Schedule): Form => ({
    name: s.name,
    description: s.description ?? '',
    cron: s.cron ?? '',
    timezone: s.timezone || 'Asia/Manila',
    target: s.pipeline ? 'pipeline' : 'job',
    jobName: s.job?.name ?? '',
    queue: s.job?.queue ?? 'default',
    pipeline: s.pipeline ?? '',
    params: Object.entries(s.params ?? {})
        .map(([k, v]) => `${k}=${v}`)
        .join('\n'),
    overlap: (s.overlap ?? 'OVERLAP_SKIP')
        .replace('OVERLAP_', '')
        .toLowerCase()
        .replace('unspecified', 'skip') as Form['overlap'],
    catchUp: (s.catchUp ?? 'CATCH_UP_NONE')
        .replace('CATCH_UP_', '')
        .toLowerCase()
        .replace('unspecified', 'none') as Form['catchUp'],
    catchUpWindowS: s.catchUpWindowS ? String(s.catchUpWindowS) : '',
    jitterS: s.jitterS ? String(s.jitterS) : '',
    enabled: s.enabled === true,
});

/** Cron has 5 or 6 fields (or an @alias): enough to catch a typo before Flow reads it in full */
const cronOk = (c: string) =>
    /^@(yearly|annually|monthly|weekly|daily|midnight|hourly)$/.test(
        c.trim(),
    ) || [5, 6].includes(c.trim().split(/\s+/).length);

function Editor({
    initial,
    onClose,
}: {
    initial: Form | null;
    onClose: () => void;
}) {
    const [at, setAt] = useState(0);
    const [f, setF] = useState<Form>(initial ?? blank());
    const [errors, setErrors] = useState<Record<string, string>>({});
    const [busy, setBusy] = useState(false);
    const editing = initial !== null;
    const set = <K extends keyof Form>(k: K, v: Form[K]) =>
        setF((cur) => ({ ...cur, [k]: v }));

    const problem = [
        !/^[A-Za-z0-9._-]+$/.test(f.name)
            ? 'Give it a name: letters, digits, dot, dash or underscore.'
            : !cronOk(f.cron)
              ? 'Cron needs 5 or 6 fields, like 0 2 * * *, or an alias such as @hourly.'
              : null,
        f.target === 'job'
            ? f.jobName.trim() === ''
                ? 'Name the job it runs.'
                : null
            : f.pipeline.trim() === ''
              ? 'Name the pipeline it runs.'
              : null,
        f.catchUp === 'once' && !/^\d*$/.test(f.catchUpWindowS)
            ? 'The window is a number of seconds.'
            : !/^\d*$/.test(f.jitterS)
              ? 'Jitter is a number of seconds.'
              : null,
    ][at];

    const save = () => {
        const params = Object.fromEntries(
            f.params
                .split('\n')
                .map((l) => l.trim())
                .filter(Boolean)
                .map((l) => {
                    const i = l.indexOf('=');

                    return i < 0
                        ? [l, '']
                        : [l.slice(0, i).trim(), l.slice(i + 1).trim()];
                }),
        );
        router.put(
            flow.schedules.save.url(),
            {
                ...f,
                params,
                catchUpWindowS:
                    f.catchUpWindowS === '' ? null : Number(f.catchUpWindowS),
                jitterS: f.jitterS === '' ? null : Number(f.jitterS),
            },
            {
                preserveScroll: true,
                onStart: () => setBusy(true),
                onFinish: () => setBusy(false),
                onError: setErrors,
                onSuccess: onClose,
            },
        );
    };

    return (
        <div className="flex flex-col gap-4">
            <StepRail
                steps={STEPS}
                at={at}
                onPick={(i) => i <= at && setAt(i)}
            />
            {at === 0 && (
                <div className="flex flex-col gap-4">
                    <Field label="Name" htmlFor="sc-name" error={errors.name}>
                        <Input
                            id="sc-name"
                            value={f.name}
                            disabled={editing}
                            onChange={(e) => set('name', e.target.value)}
                            placeholder="nightly-backup"
                        />
                    </Field>
                    <Field
                        label="Cron"
                        htmlFor="sc-cron"
                        hint="Minute hour day month weekday, e.g. 0 2 * * * is every day at 2:00 AM."
                        error={errors.cron}
                    >
                        <Input
                            id="sc-cron"
                            className="font-mono"
                            value={f.cron}
                            onChange={(e) => set('cron', e.target.value)}
                        />
                    </Field>
                    <Field
                        label="Time zone"
                        htmlFor="sc-tz"
                        error={errors.timezone}
                    >
                        <Select
                            value={f.timezone}
                            onValueChange={(v) => set('timezone', v)}
                        >
                            <SelectTrigger id="sc-tz" className="w-full">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                {(ZONES.includes(f.timezone)
                                    ? ZONES
                                    : [f.timezone, ...ZONES]
                                ).map((z) => (
                                    <SelectItem key={z} value={z}>
                                        {z}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    </Field>
                    <Field label="Note" htmlFor="sc-desc">
                        <Input
                            id="sc-desc"
                            value={f.description}
                            onChange={(e) => set('description', e.target.value)}
                        />
                    </Field>
                </div>
            )}
            {at === 1 && (
                <div className="flex flex-col gap-4">
                    <Field label="Runs">
                        <Select
                            value={f.target}
                            onValueChange={(v) =>
                                set('target', v as Form['target'])
                            }
                        >
                            <SelectTrigger className="w-full">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                <SelectItem value="job">A job</SelectItem>
                                <SelectItem value="pipeline">
                                    A pipeline
                                </SelectItem>
                            </SelectContent>
                        </Select>
                    </Field>
                    {f.target === 'job' ? (
                        <div className="grid gap-4 sm:grid-cols-2">
                            <Field
                                label="Job name"
                                htmlFor="sc-job"
                                error={errors.jobName}
                            >
                                <Input
                                    id="sc-job"
                                    value={f.jobName}
                                    onChange={(e) =>
                                        set('jobName', e.target.value)
                                    }
                                    placeholder="ribs.backup"
                                />
                            </Field>
                            <Field label="Queue" htmlFor="sc-queue">
                                <Input
                                    id="sc-queue"
                                    value={f.queue}
                                    onChange={(e) =>
                                        set('queue', e.target.value)
                                    }
                                />
                            </Field>
                        </div>
                    ) : (
                        <>
                            <Field
                                label="Pipeline"
                                htmlFor="sc-pipe"
                                error={errors.pipeline}
                            >
                                <Input
                                    id="sc-pipe"
                                    value={f.pipeline}
                                    onChange={(e) =>
                                        set('pipeline', e.target.value)
                                    }
                                    placeholder="deploy-demo"
                                />
                            </Field>
                            <Field
                                label="Parameters"
                                htmlFor="sc-params"
                                hint="One per line: name=value"
                            >
                                <Textarea
                                    id="sc-params"
                                    className="font-mono"
                                    rows={3}
                                    value={f.params}
                                    onChange={(e) =>
                                        set('params', e.target.value)
                                    }
                                />
                            </Field>
                        </>
                    )}
                </div>
            )}
            {at === 2 && (
                <div className="flex flex-col gap-4">
                    <Field
                        label="If the last run is still going"
                        hint="Skip this one, let one wait behind it, or run both."
                    >
                        <Select
                            value={f.overlap}
                            onValueChange={(v) =>
                                set('overlap', v as Form['overlap'])
                            }
                        >
                            <SelectTrigger className="w-full">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                <SelectItem value="skip">
                                    Skip this run
                                </SelectItem>
                                <SelectItem value="queue">
                                    Let one wait
                                </SelectItem>
                                <SelectItem value="allow">
                                    Run anyway
                                </SelectItem>
                            </SelectContent>
                        </Select>
                    </Field>
                    <Field
                        label="If Flow missed a run"
                        hint="Catch up fires it once, only inside the window."
                    >
                        <Select
                            value={f.catchUp}
                            onValueChange={(v) =>
                                set('catchUp', v as Form['catchUp'])
                            }
                        >
                            <SelectTrigger className="w-full">
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent>
                                <SelectItem value="none">
                                    Don’t catch up
                                </SelectItem>
                                <SelectItem value="once">
                                    Catch up once
                                </SelectItem>
                            </SelectContent>
                        </Select>
                    </Field>
                    <div className="grid gap-4 sm:grid-cols-2">
                        <Field
                            label="Catch-up window (seconds)"
                            htmlFor="sc-window"
                        >
                            <Input
                                id="sc-window"
                                inputMode="numeric"
                                disabled={f.catchUp === 'none'}
                                value={f.catchUpWindowS}
                                onChange={(e) =>
                                    set('catchUpWindowS', e.target.value)
                                }
                                placeholder="3600"
                            />
                        </Field>
                        <Field
                            label="Jitter (seconds)"
                            htmlFor="sc-jitter"
                            hint="A random delay up to this, so many schedules don’t fire together."
                        >
                            <Input
                                id="sc-jitter"
                                inputMode="numeric"
                                value={f.jitterS}
                                onChange={(e) => set('jitterS', e.target.value)}
                                placeholder="0"
                            />
                        </Field>
                    </div>
                    <label className="flex items-center gap-2 text-sm">
                        <Switch
                            checked={f.enabled}
                            onCheckedChange={(v) => set('enabled', v)}
                        />{' '}
                        On
                    </label>
                </div>
            )}
            {problem && <FieldError error={problem} />}
            <FieldError error={errors.flow} />
            <div className="flex items-center justify-between">
                <Button
                    variant="outline"
                    disabled={at === 0}
                    onClick={() => setAt(at - 1)}
                >
                    <ArrowLeft className="size-4" /> Back
                </Button>
                {at < STEPS.length - 1 ? (
                    <Button disabled={!!problem} onClick={() => setAt(at + 1)}>
                        Next <ArrowRight className="size-4" />
                    </Button>
                ) : (
                    <Button disabled={busy} onClick={save}>
                        <Check className="size-4" />{' '}
                        {busy ? 'Saving…' : 'Save schedule'}
                    </Button>
                )}
            </div>
        </div>
    );
}

export default function FlowSchedules({
    selected,
    schedules,
    history,
}: {
    selected: string | null;
    schedules?: Answer<Paged<Schedule>>;
    history?: Answer<Paged<Fire>> | null;
}) {
    const owner = useOwner();
    const [search, setSearch] = useSearchParams();
    // Timeline first (owner, 2026-11-18); a link to one schedule's history (?history=) lands on the list that holds it
    const view = (search.get('view') ?? (selected ? 'list' : 'timeline')) === 'list' ? 'list' : 'timeline';
    const phone = useMedia('(max-width: 639px)');
    const windowS = WINDOWS.includes(Number(search.get('window')))
        ? Number(search.get('window'))
        : phone
          ? PHONE_WINDOW
          : DEFAULT_WINDOW;
    const rows = Math.max(PAGE_ROWS, Number(search.get('rows')) || PAGE_ROWS);
    const notch = WINDOWS.indexOf(windowS);
    const setParam = (key: string, value: string) =>
        setSearch(
            (cur) => {
                const next = new URLSearchParams(cur);

                next.set(key, value);

                return next;
            },
            { replace: true, preventScrollReset: true },
        );
    const [edit, setEdit] = useState<Form | null | 'new'>(null);
    const [drop, setDrop] = useState<Schedule | null>(null);
    const reason = owner ? undefined : OWNER_ONLY_REASON;
    useFlowLive(['flow.schedules', 'flow.jobs'], {
        only: selected ? ['schedules', 'history'] : ['schedules'],
        every: 10000,
        enabled: edit === null,
    });

    const columns: ColumnDef<Schedule>[] = [
        {
            id: 'name',
            header: 'Schedule',
            cell: ({ row: { original: s } }) => (
                <div className="flex min-w-0 flex-col">
                    <span className="font-medium">{s.name}</span>
                    <span className="text-xs text-muted-foreground">
                        {s.human || `${s.cron} · ${s.timezone || 'Asia/Manila'}`}
                    </span>
                </div>
            ),
        },
        {
            id: 'target',
            header: 'Runs',
            cell: ({ row: { original: s } }) =>
                s.pipeline
                    ? `pipeline ${s.pipeline}`
                    : `job ${s.job?.name ?? '?'}`,
        },
        {
            id: 'next',
            header: 'Next run',
            cell: ({ row: { original: s } }) =>
                s.enabled ? (
                    fWhen(s.nextAt)
                ) : (
                    <span className="text-muted-foreground">off</span>
                ),
        },
        {
            id: 'last',
            header: 'Last run',
            cell: ({ row: { original: s } }) =>
                s.lastAt ? (
                    <span>
                        {fAgo(s.lastAt)}{' '}
                        <span className="text-muted-foreground">
                            ({fireOutcome(s.lastStatus)})
                        </span>
                    </span>
                ) : (
                    '—'
                ),
        },
        {
            id: 'on',
            header: 'On',
            cell: ({ row: { original: s } }) => (
                <Switch
                    aria-label={`${s.name} on or off`}
                    checked={s.enabled === true}
                    disabled={!owner}
                    title={reason}
                    onClick={(e) => e.stopPropagation()}
                    onCheckedChange={(v) =>
                        router.post(
                            flow.schedules.enable.url({ name: s.name }),
                            { enabled: v },
                            { preserveScroll: true, only: ['schedules'] },
                        )
                    }
                />
            ),
        },
        {
            id: 'actions',
            header: '',
            cell: ({ row: { original: s } }) => (
                <div
                    className="flex flex-nowrap gap-1.5 whitespace-nowrap"
                    onClick={(e) => e.stopPropagation()}
                >
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={!owner}
                        title={reason}
                        onClick={() =>
                            router.post(
                                flow.schedules.run.url({ name: s.name }),
                                {},
                                {
                                    preserveScroll: true,
                                    only: ['schedules', 'history'],
                                },
                            )
                        }
                    >
                        <Play className="size-4" /> Run now
                    </Button>
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={!owner}
                        title={reason}
                        onClick={() => setEdit(fromSchedule(s))}
                    >
                        <Pencil className="size-4" /> Edit
                    </Button>
                    <Button
                        size="sm"
                        variant="ghost"
                        disabled={!owner}
                        title={reason}
                        onClick={() => setDrop(s)}
                        aria-label={`Delete ${s.name}`}
                    >
                        <Trash2 className="size-4" />
                    </Button>
                </div>
            ),
        },
    ];

    const target = schedules && !isError(schedules) ? schedules.data.find((s) => s.name === selected) : undefined;

    const fires: ColumnDef<Fire>[] = [
        {
            id: 'due',
            header: 'Due',
            cell: ({ row }) => fWhen(row.original.dueAt),
        },
        {
            id: 'fired',
            header: 'Fired',
            cell: ({ row }) => fAgo(row.original.firedAt),
        },
        {
            id: 'outcome',
            header: 'Outcome',
            cell: ({ row }) => fireOutcome(row.original.outcome),
        },
        {
            id: 'ref',
            header: 'Job or run',
            cell: ({ row }) => {
                const ref = row.original.ref;

                if (!ref) {
                    return '—';
                }

                // the schedule's own target by name; the link opens that job or run
                const pipeline = target?.pipeline;
                const href = pipeline ? flow.pipelines.runs.show.url({ id: ref }) : flow.jobs.show.url({ id: ref });
                const name = pipeline ? `${pipeline}, run` : (target?.job?.name ?? 'job');

                return (
                    <Link href={href} className="text-sm underline-offset-2 hover:underline" onClick={(e) => e.stopPropagation()}>
                        {name}
                    </Link>
                );
            },
        },
        {
            id: 'state',
            header: 'State now',
            cell: ({ row }) =>
                row.original.state ? (
                    <StateBadge state={row.original.state} />
                ) : (
                    '—'
                ),
        },
    ];

    return (
        <FlowShell
            title="Schedules"
            description="Cron, but every run is a Flow job or pipeline run with a record. Times are in the schedule’s time zone."
            ownerWhat="turn schedules on or off, run them now or edit them"
            waiting={schedules === undefined}
            actions={
                <Button
                    disabled={!owner}
                    title={reason}
                    onClick={() => setEdit('new')}
                >
                    <Plus className="size-4" /> New schedule
                </Button>
            }
        >
            <div className="flex flex-wrap items-end gap-x-6 gap-y-3" data-testid="schedule-toolbar">
                <ToggleGroup
                    type="single"
                    value={view}
                    onValueChange={(v) => v && setParam('view', v)}
                    variant="outline"
                    size="sm"
                    aria-label="View"
                    data-testid="schedule-view"
                >
                    <ToggleGroupItem value="timeline" aria-label="Timeline view">
                        <GitCommitHorizontal className="size-4" /> Timeline
                    </ToggleGroupItem>
                    <ToggleGroupItem value="list" aria-label="List view">
                        <List className="size-4" /> List
                    </ToggleGroupItem>
                </ToggleGroup>
                {view === 'timeline' && (
                    <div className="flex min-w-48 max-w-md flex-1 flex-col gap-1">
                        <div className="flex items-center justify-between text-xs text-muted-foreground">
                            <label htmlFor="schedule-window" className="flex items-center gap-1.5">
                                <Clock className="size-3.5" /> Window
                            </label>
                            <span className="font-medium text-foreground tabular-nums">±{span(windowS)}</span>
                        </div>
                        <input
                            id="schedule-window"
                            type="range"
                            min={0}
                            max={WINDOWS.length - 1}
                            step={1}
                            value={notch}
                            list="schedule-window-notches"
                            aria-label="Window either side of now"
                            aria-valuetext={`${span(windowS)} either side of now`}
                            data-testid="schedule-window"
                            className="h-2 w-full cursor-pointer accent-primary"
                            onChange={(e) => setParam('window', String(WINDOWS[Number(e.target.value)]))}
                        />
                        <datalist id="schedule-window-notches">
                            {WINDOWS.map((_, i) => (
                                <option key={i} value={i} />
                            ))}
                        </datalist>
                        <div className="flex justify-between text-[10px] text-muted-foreground">
                            <span>{span(WINDOWS[0])}</span>
                            <span>{span(WINDOWS[WINDOWS.length - 1])}</span>
                        </div>
                    </div>
                )}
            </div>

            {view === 'timeline' ? (
                <ScheduleTimeline
                    windowS={windowS}
                    limit={rows}
                    onMore={() => setParam('rows', String(rows + PAGE_ROWS))}
                    canChange={owner}
                    onNew={() => setEdit('new')}
                />
            ) : isError(schedules) ? (
                <Unavailable answer={schedules} />
            ) : (
                <DataTable
                    page={schedules}
                    only={['schedules']}
                    columns={columns}
                    getRowId={(s) => s.name}
                    search={false}
                    noun={['schedule', 'schedules']}
                    onRowClick={(s) =>
                        router.get(
                            flow.schedules.index.url({
                                query: { history: s.name },
                            }),
                            {},
                            { preserveScroll: true, preserveState: true },
                        )
                    }
                    rowClassName={(s) =>
                        s.name === selected ? 'bg-muted/60' : undefined
                    }
                    empty={
                        <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                            <CalendarClock className="size-8" />
                            <p className="font-medium text-foreground">
                                No schedules yet
                            </p>
                            <p>
                                Press New schedule to run a job or pipeline on a
                                cron.
                            </p>
                        </div>
                    }
                    renderCard={(s) => (
                        <div className="flex flex-col gap-2 rounded-xl border bg-card p-3 text-sm">
                            <div className="flex items-center justify-between gap-2">
                                <span className="font-medium">{s.name}</span>
                                <Switch
                                    aria-label={`${s.name} on or off`}
                                    checked={s.enabled === true}
                                    disabled={!owner}
                                    title={reason}
                                    onCheckedChange={(v) =>
                                        router.post(
                                            flow.schedules.enable.url({
                                                name: s.name,
                                            }),
                                            { enabled: v },
                                            {
                                                preserveScroll: true,
                                                only: ['schedules'],
                                            },
                                        )
                                    }
                                />
                            </div>
                            <span className="text-muted-foreground">
                                {s.human || s.cron}
                            </span>
                            <span className="text-xs text-muted-foreground">
                                Next {s.enabled ? fWhen(s.nextAt) : 'off'} ·
                                last {fAgo(s.lastAt)}
                            </span>
                            <div className="flex flex-wrap gap-1.5">
                                <Button
                                    size="sm"
                                    variant="outline"
                                    disabled={!owner}
                                    title={reason}
                                    onClick={() =>
                                        router.post(
                                            flow.schedules.run.url({
                                                name: s.name,
                                            }),
                                            {},
                                            {
                                                preserveScroll: true,
                                                only: ['schedules', 'history'],
                                            },
                                        )
                                    }
                                >
                                    <Play className="size-4" /> Run now
                                </Button>
                                <Button
                                    size="sm"
                                    variant="outline"
                                    disabled={!owner}
                                    title={reason}
                                    onClick={() => setEdit(fromSchedule(s))}
                                >
                                    <Pencil className="size-4" /> Edit
                                </Button>
                                <Button
                                    size="sm"
                                    variant="outline"
                                    onClick={() =>
                                        router.get(
                                            flow.schedules.index.url({
                                                query: { history: s.name },
                                            }),
                                            {},
                                            {
                                                preserveScroll: true,
                                                preserveState: true,
                                            },
                                        )
                                    }
                                >
                                    <History className="size-4" /> History
                                </Button>
                                <Button
                                    size="sm"
                                    variant="outline"
                                    disabled={!owner}
                                    title={reason}
                                    aria-label={`Delete ${s.name}`}
                                    onClick={() => setDrop(s)}
                                >
                                    <Trash2 className="size-4" /> Delete
                                </Button>
                            </div>
                        </div>
                    )}
                />
            )}

            {selected && (
                <section className="flex flex-col gap-3" data-test="history">
                    <div className="flex items-center justify-between gap-2">
                        <h2 className="flex items-center gap-2 text-base font-medium">
                            <History className="size-4" /> History of {selected}
                        </h2>
                        <Button
                            size="sm"
                            variant="ghost"
                            onClick={() =>
                                router.get(
                                    flow.schedules.index.url(),
                                    {},
                                    { preserveScroll: true },
                                )
                            }
                        >
                            <X className="size-4" /> Close
                        </Button>
                    </div>
                    {isError(history) ? (
                        <Unavailable answer={history} />
                    ) : (
                        <DataTable
                            page={history ?? undefined}
                            only={['history']}
                            columns={fires}
                            search={false}
                            noun={['run', 'runs']}
                            empty={
                                <p className="px-4 py-10 text-center text-sm text-muted-foreground">
                                    This schedule hasn’t fired yet.
                                </p>
                            }
                        />
                    )}
                </section>
            )}

            <Dialog
                open={edit !== null}
                onOpenChange={(o) => !o && setEdit(null)}
            >
                <DialogContent className="scroll-thin max-h-[90vh] overflow-y-auto sm:max-w-xl">
                    <DialogHeader>
                        <DialogTitle>
                            {edit === 'new'
                                ? 'New schedule'
                                : `Edit ${(edit as Form | null)?.name}`}
                        </DialogTitle>
                        <DialogDescription>
                            Three short steps: when, what runs, and the rules.
                        </DialogDescription>
                    </DialogHeader>
                    {edit !== null && (
                        <Editor
                            initial={edit === 'new' ? null : edit}
                            onClose={() => setEdit(null)}
                        />
                    )}
                </DialogContent>
            </Dialog>
            <ConfirmDialog
                open={drop !== null}
                onOpenChange={(o) => !o && setDrop(null)}
                title={`Delete ${drop?.name}?`}
                confirm="Delete the schedule"
                icon={<Trash2 className="size-4" />}
                onConfirm={() =>
                    drop &&
                    router.delete(
                        flow.schedules.destroy.url({ name: drop.name }),
                        { preserveScroll: true },
                    )
                }
            >
                It stops firing. Runs it already made stay in Flow.
            </ConfirmDialog>
        </FlowShell>
    );
}
