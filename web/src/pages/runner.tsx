import { Link } from '@/components/link';
import type { ColumnDef } from '@tanstack/react-table';
import { ArrowLeft, History } from 'lucide-react';
import { useState } from 'react';
import { DataTable } from '@/components/data-table';
import {
    Boundary,
    fAgo,
    fWhen,
    FlowShell,
    StateBadge,
    Unavailable,
    useFlowLive,
} from '@/components/flow/flow-ui';
import { JobBody } from '@/components/flow/job-detail';
import {
    HostBars,
    isIdle,
    kindOf,
    RunnerActions,
} from '@/components/flow/runner-bits';
import type { Answer, Job, Paged, RunnerDetail } from '@/components/flow/types';
import { isError, num } from '@/components/flow/types';
import { LineChart, SERIES_COLORS } from '@/components/chart';
import { uptime } from '@/components/radiance';
import { Button } from '@/components/ui/button';
import {
    Sheet,
    SheetContent,
    SheetDescription,
    SheetHeader,
    SheetTitle,
} from '@/components/ui/sheet';
import flow from '@/lib/routes';

const COLUMNS: ColumnDef<Job>[] = [
    {
        id: 'name',
        header: 'Job',
        cell: ({ row }) => (
            <span className="font-medium">{row.original.spec?.name}</span>
        ),
    },
    {
        id: 'state',
        header: 'State',
        cell: ({ row }) => <StateBadge state={row.original.state} />,
    },
    {
        id: 'queue',
        header: 'Queue',
        cell: ({ row }) => row.original.spec?.queue || 'default',
    },
    {
        id: 'created',
        header: 'Started',
        cell: ({ row }) => fAgo(row.original.createdAt),
    },
];

function Row({ k, children }: { k: string; children: React.ReactNode }) {
    return (
        <div className="flex gap-3 py-1 text-sm">
            <dt className="w-32 shrink-0 text-muted-foreground">{k}</dt>
            <dd className="min-w-0 flex-1 break-words">{children}</dd>
        </div>
    );
}

function Detail({ detail }: { detail: RunnerDetail }) {
    const r = detail.runner;
    const kind = kindOf(r);
    const load = detail.load ?? [];
    const t = load.map((p) => Math.floor(num(p.at) / 1000));

    return (
        <>
            <div className="flex flex-wrap items-center gap-3">
                <span className="grid size-10 place-items-center rounded-lg border bg-muted text-muted-foreground">
                    <kind.icon className="size-5" />
                </span>
                <div>
                    <p className="font-medium">
                        {kind.label}
                        {r.host ? ` on ${r.host}` : ''}
                    </p>
                    <p className="text-xs text-muted-foreground">
                        Up{' '}
                        {num(detail.uptimeS) > 0
                            ? uptime(num(detail.uptimeS))
                            : '—'}{' '}
                        · heartbeat {fAgo(r.lastHeartbeat)}
                    </p>
                </div>
                <StateBadge runner idle={isIdle(r)} state={r.state} />
                <div className="ml-auto">
                    <RunnerActions runner={r} />
                </div>
            </div>

            <div className="grid gap-4 lg:grid-cols-2">
                <section className="rounded-xl border bg-card p-4">
                    <h2 className="mb-2 text-base font-medium">
                        Configuration
                    </h2>
                    <dl>
                        <Row k="Labels">
                            {(r.labels ?? []).join(', ') || '—'}
                        </Row>
                        <Row k="Queues">
                            {(r.queues ?? []).join(', ') || 'all'}
                        </Row>
                        <Row k="Job names">
                            {(r.jobNames ?? []).join(', ') || 'all'}
                        </Row>
                        {r.url && (
                            <Row k="URL">
                                <code className="font-mono text-xs">
                                    {r.url}
                                </code>
                            </Row>
                        )}
                        <Row k="Capacity">
                            {r.capacity ?? 1} at once ·{' '}
                            {(r.currentJobs ?? []).length} now
                        </Row>
                        <Row k="Version">{r.version || '—'}</Row>
                        <Row k="Offline alert">
                            {num(r.offlineAlertS) > 0
                                ? `after ${r.offlineAlertS} s`
                                : 'off'}
                        </Row>
                        <Row k="Registered">{fWhen(r.createdAt)}</Row>
                    </dl>
                </section>
                <section className="flex flex-col gap-3 rounded-xl border bg-card p-4">
                    <h2 className="text-base font-medium">Token and host</h2>
                    <dl>
                        <Row k="Token last used">
                            {num(r.tokenLastUsed) > 0
                                ? `${fAgo(r.tokenLastUsed)} (${fWhen(r.tokenLastUsed)})`
                                : 'never'}
                        </Row>
                        <Row k="From address">{r.tokenLastIp || '—'}</Row>
                        <Row k="Today">
                            {num(r.doneToday)} done, {num(r.failedToday)} failed
                            {num(r.avgRuntimeMs) > 0
                                ? `, ${Math.round(num(r.avgRuntimeMs))} ms on average`
                                : ''}
                        </Row>
                    </dl>
                    <HostBars stats={r.stats} />
                </section>
            </div>

            <section
                className="grid gap-4 rounded-xl border bg-card p-4 lg:grid-cols-2"
                data-test="runner-charts"
            >
                {t.length === 0 ? (
                    <p className="text-sm text-muted-foreground lg:col-span-2">
                        No jobs in the last hour, so there is nothing to chart
                        yet.
                    </p>
                ) : (
                    <>
                        <LineChart
                            title="Jobs per minute"
                            t={t}
                            span={60}
                            series={[
                                {
                                    name: 'jobs',
                                    color: SERIES_COLORS[0],
                                    values: load.map((p) => num(p.count)),
                                },
                                {
                                    name: 'failed',
                                    color: SERIES_COLORS[4],
                                    values: load.map((p) => num(p.failed)),
                                },
                            ]}
                            format={(v) => `${Math.round(v)}`}
                        />
                        <LineChart
                            title="Average runtime (ms)"
                            t={t}
                            span={60}
                            series={[
                                {
                                    name: 'runtime',
                                    color: SERIES_COLORS[1],
                                    values: load.map(
                                        (p) => p.runtimeAvgMs ?? 0,
                                    ),
                                },
                            ]}
                            format={(v) => `${Math.round(v)}`}
                        />
                    </>
                )}
            </section>
        </>
    );
}

export default function FlowRunner({
    id,
    detail,
    jobs,
}: {
    id: string;
    detail?: Answer<RunnerDetail>;
    jobs?: Answer<Paged<Job>>;
}) {
    const [open, setOpen] = useState<Job | null>(null);
    useFlowLive(['flow.runners'], { only: ['detail'], enabled: open === null });
    const name = detail && !isError(detail) ? detail.runner.name : id;

    return (
        <FlowShell
            title={name}
            description="One runner: its configuration, load and job history."
            ownerWhat="approve, pause, drain, rotate or remove this runner"
            actions={
                <Button variant="outline" asChild>
                    <Link href={flow.runners.index()}>
                        <ArrowLeft className="size-4" /> All runners
                    </Link>
                </Button>
            }
        >
            <Boundary data={detail}>{(d) => <Detail detail={d} />}</Boundary>
            <section className="flex flex-col gap-3">
                <h2 className="flex items-center gap-2 text-base font-medium">
                    <History className="size-4" /> Job history
                </h2>
                {isError(jobs) ? (
                    <Unavailable answer={jobs} />
                ) : (
                    <DataTable
                        page={jobs}
                        only={['jobs']}
                        columns={COLUMNS}
                        getRowId={(j) => j.id}
                        search={false}
                        noun={['job', 'jobs']}
                        onRowClick={setOpen}
                        empty={
                            <p className="px-4 py-10 text-center text-sm text-muted-foreground">
                                This runner hasn’t run a job yet.
                            </p>
                        }
                    />
                )}
            </section>
            <Sheet
                open={open !== null}
                onOpenChange={(o) => !o && setOpen(null)}
            >
                <SheetContent className="scroll-thin w-full overflow-y-auto sm:max-w-xl">
                    <SheetHeader>
                        <SheetTitle>{open?.spec?.name}</SheetTitle>
                        <SheetDescription>Job details.</SheetDescription>
                    </SheetHeader>
                    <div className="px-4 pb-6">
                        {open && <JobBody id={open.id} />}
                    </div>
                </SheetContent>
            </Sheet>
        </FlowShell>
    );
}
