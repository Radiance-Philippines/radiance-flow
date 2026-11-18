import type { ColumnDef } from '@tanstack/react-table';
import {
    BellOff,
    CheckCircle2,
    History,
    Hourglass,
    ListChecks,
    PlayCircle,
    XCircle,
} from 'lucide-react';
import { useLocation, useNavigate } from 'react-router';
import flow from '@/lib/routes';
import { DataTable, visitList } from '@/components/data-table';
import {
    fAgo,
    FlowShell,
    StateBadge,
    Unavailable,
    useFlowLive,
} from '@/components/flow/flow-ui';
import { JobBody } from '@/components/flow/job-detail';
import type { Answer, Job, Paged } from '@/components/flow/types';
import { isError, num } from '@/components/flow/types';
import { Pills } from '@/components/pills';
import {
    Sheet,
    SheetContent,
    SheetDescription,
    SheetHeader,
    SheetTitle,
} from '@/components/ui/sheet';

const TABS = [
    { value: 'recent', title: 'Recent', icon: History },
    { value: 'pending', title: 'Pending', icon: Hourglass },
    { value: 'running', title: 'Running', icon: PlayCircle },
    { value: 'completed', title: 'Completed', icon: CheckCircle2 },
    { value: 'failed', title: 'Failed', icon: XCircle },
    { value: 'silenced', title: 'Silenced', icon: BellOff },
] as const;

type Tab = (typeof TABS)[number]['value'];

const COLUMNS: ColumnDef<Job>[] = [
    {
        id: 'name',
        header: 'Job',
        cell: ({ row }) => (
            <div className="flex min-w-0 flex-col">
                <span className="font-medium">{row.original.spec?.name}</span>
                <span className="truncate text-xs text-muted-foreground">
                    {(row.original.spec?.tags ?? []).join(' · ') ||
                        row.original.id}
                </span>
            </div>
        ),
    },
    {
        id: 'queue',
        header: 'Queue',
        cell: ({ row }) => row.original.spec?.queue || 'default',
    },
    {
        id: 'state',
        header: 'State',
        cell: ({ row }) => <StateBadge state={row.original.state} />,
    },
    {
        id: 'attempts',
        header: 'Tries',
        cell: ({ row }) => num(row.original.attempts),
    },
    {
        id: 'runner',
        header: 'Runner',
        cell: ({ row }) => row.original.runner || '—',
    },
    {
        id: 'created',
        header: 'Created',
        cell: ({ row }) => fAgo(row.original.createdAt),
    },
];

export default function FlowJobs({
    tab,
    jobs,
    routeParams,
}: {
    tab: Tab;
    jobs?: Answer<Paged<Job>>;
    routeParams?: { id?: string };
}) {
    // /jobs/:id is the sheet over the list
    const navigate = useNavigate();
    const { search } = useLocation();
    const openId = routeParams?.id ?? null;
    const known =
        jobs && !isError(jobs)
            ? (jobs.data.find((j) => j.id === openId) ?? null)
            : null;
    const open: { id: string; spec?: Job['spec'] } | null =
        openId === null ? null : (known ?? { id: openId });
    const setOpen = (j: Job | null) =>
        navigate(
            j === null
                ? `${flow.jobs.index.url()}${search}`
                : `${flow.jobs.show.url({ id: j.id })}${search}`,
        );
    useFlowLive(['flow.jobs'], {
        only: ['jobs'],
        every: 5000,
        enabled: openId === null && (tab === 'running' || tab === 'pending'),
    });

    return (
        <FlowShell
            title="Jobs"
            description="Every job Flow runs, by state. Pick one to see its payload, attempts and logs."
            ownerWhat="retry, cancel or delete jobs"
            waiting={jobs === undefined}
        >
            <Pills
                id="flow-jobs-tab"
                label="Job states"
                value={tab}
                onChange={(v) =>
                    visitList(
                        { state: v === 'recent' ? null : v },
                        { only: ['jobs', 'tab'] },
                    )
                }
                items={TABS.map((t) => ({ ...t }))}
            />
            {isError(jobs) ? (
                <Unavailable answer={jobs} />
            ) : (
                <DataTable
                    page={jobs}
                    only={['jobs']}
                    columns={COLUMNS}
                    getRowId={(j) => j.id}
                    searchPlaceholder="Search by job name or tag…"
                    noun={['job', 'jobs']}
                    onRowClick={setOpen}
                    empty={
                        <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                            <ListChecks className="size-8" />
                            <p className="font-medium text-foreground">
                                No {tab === 'recent' ? '' : `${tab} `}jobs
                            </p>
                            <p>
                                {tab === 'failed'
                                    ? 'Nothing has failed. Good.'
                                    : 'Jobs show here as apps send them to Flow.'}
                            </p>
                        </div>
                    }
                    renderCard={(j) => (
                        <button
                            type="button"
                            onClick={() => setOpen(j)}
                            className="flex w-full flex-col gap-1.5 rounded-xl border bg-card p-3 text-left text-sm"
                        >
                            <span className="flex items-center justify-between gap-2">
                                <span className="font-medium">
                                    {j.spec?.name}
                                </span>
                                <StateBadge state={j.state} />
                            </span>
                            <span className="text-xs text-muted-foreground">
                                {j.spec?.queue || 'default'} · {num(j.attempts)}{' '}
                                tries · {fAgo(j.createdAt)}
                            </span>
                        </button>
                    )}
                />
            )}
            <Sheet
                open={open !== null}
                onOpenChange={(o) => !o && setOpen(null)}
            >
                <SheetContent className="scroll-thin w-full overflow-y-auto sm:max-w-xl">
                    <SheetHeader>
                        <SheetTitle>{open?.spec?.name ?? 'Job'}</SheetTitle>
                        <SheetDescription>
                            Job details, refreshed every 2 seconds while it
                            runs.
                        </SheetDescription>
                    </SheetHeader>
                    <div className="px-4 pb-6">
                        {open && (
                            <JobBody id={open.id} onChanged={() => undefined} />
                        )}
                    </div>
                </SheetContent>
            </Sheet>
        </FlowShell>
    );
}
