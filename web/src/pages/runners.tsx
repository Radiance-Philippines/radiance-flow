import { Link } from '@/components/link';
import type { ColumnDef } from '@tanstack/react-table';
import { Cpu, PlusCircle, Tags } from 'lucide-react';
import { DataTable } from '@/components/data-table';
import {
    fAgo,
    FlowShell,
    StateBadge,
    Unavailable,
    useFlowLive,
    useOwner,
} from '@/components/flow/flow-ui';
import {
    HostBars,
    isIdle,
    kindOf,
    RunnerActions,
} from '@/components/flow/runner-bits';
import type { Answer, Paged, Runner } from '@/components/flow/types';
import { isError, num } from '@/components/flow/types';
import { Button } from '@/components/ui/button';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import flow from '@/lib/routes';

export function RunnerCard({ r }: { r: Runner }) {
    const kind = kindOf(r);

    return (
        <div
            className="flex h-full flex-col gap-3 rounded-xl border bg-card p-4"
            data-test={`runner-${r.name}`}
        >
            <div className="flex flex-wrap items-start gap-x-3 gap-y-2">
                <span className="grid size-10 shrink-0 place-items-center rounded-lg border bg-muted text-muted-foreground">
                    <kind.icon className="size-5" />
                </span>
                <div className="min-w-40 flex-1">
                    <Link
                        href={flow.runners.show.url({ id: r.id })}
                        className="block font-medium break-words hover:underline"
                    >
                        {r.name}
                    </Link>
                    <p className="text-xs break-words text-muted-foreground">
                        {kind.label}
                        {r.host ? ` · ${r.host}` : ''}
                        {r.version ? ` · v${r.version}` : ''}
                    </p>
                </div>
                <StateBadge runner idle={isIdle(r)} state={r.state} />
            </div>
            {(r.labels?.length ?? 0) > 0 && (
                <div className="flex flex-wrap items-center gap-1">
                    <Tags className="size-3.5 text-muted-foreground" />
                    {r.labels?.map((l) => (
                        <span
                            key={l}
                            className="rounded-full border bg-muted px-2 py-0.5 text-xs"
                        >
                            {l}
                        </span>
                    ))}
                </div>
            )}
            <dl className="grid grid-cols-2 gap-x-3 gap-y-1 text-sm">
                <dt className="text-muted-foreground">Current job</dt>
                <dd className="truncate font-mono text-xs">
                    {r.currentJobs?.[0] ? r.currentJobs[0].slice(-10) : 'none'}
                    {(r.currentJobs?.length ?? 0) > 1
                        ? ` +${(r.currentJobs?.length ?? 1) - 1}`
                        : ''}
                </dd>
                <dt className="text-muted-foreground">Capacity</dt>
                <dd>
                    {r.currentJobs?.length ?? 0} of {r.capacity ?? 1}
                </dd>
                <dt className="text-muted-foreground">Heartbeat</dt>
                <dd>{fAgo(r.lastHeartbeat)}</dd>
                <dt className="text-muted-foreground">Today</dt>
                <dd>
                    {num(r.doneToday)} done ·{' '}
                    <span
                        className={
                            num(r.failedToday) > 0
                                ? 'font-medium text-red-600'
                                : ''
                        }
                    >
                        {num(r.failedToday)} failed
                    </span>
                </dd>
            </dl>
            <HostBars stats={r.stats} />
            <div className="mt-auto flex items-center justify-between gap-2 pt-1">
                <Button size="sm" variant="outline" asChild>
                    <Link href={flow.runners.show.url({ id: r.id })}>
                        <Cpu className="size-4" /> Open
                    </Link>
                </Button>
                <RunnerActions runner={r} compact />
            </div>
        </div>
    );
}

const COLUMNS: ColumnDef<Runner>[] = [
    { id: 'name', header: 'Runner', cell: ({ row }) => row.original.name },
];

export default function FlowRunners({
    runners,
}: {
    runners?: Answer<Paged<Runner>>;
}) {
    const owner = useOwner();
    useFlowLive(['flow.runners'], { only: ['runners'] });

    return (
        <FlowShell
            title="Runners"
            description="The machines, apps and sites that run Flow’s jobs. Refreshes every 5 seconds."
            ownerWhat="register, approve, pause or remove runners"
            waiting={runners === undefined}
            actions={
                owner ? (
                    <Button asChild>
                        <Link href={flow.runners.register()}>
                            <PlusCircle className="size-4" /> Register a runner
                        </Link>
                    </Button>
                ) : (
                    <Button disabled title={OWNER_ONLY_REASON}>
                        <PlusCircle className="size-4" /> Register a runner
                    </Button>
                )
            }
        >
            {isError(runners) ? (
                <Unavailable answer={runners} />
            ) : (
                <DataTable
                    page={runners}
                    only={['runners']}
                    layout="cards"
                    cardsClassName="grid grid-cols-1 gap-4 md:grid-cols-2 2xl:grid-cols-3"
                    columns={COLUMNS}
                    getRowId={(r) => r.id}
                    searchPlaceholder="Search by name or label…"
                    noun={['runner', 'runners']}
                    renderCard={(r) => <RunnerCard r={r} />}
                    empty={
                        <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                            <Cpu className="size-8" />
                            <p className="font-medium text-foreground">
                                No runners yet
                            </p>
                            <p>
                                Press Register a runner to connect a machine, an
                                app or a site.
                            </p>
                        </div>
                    }
                />
            )}
        </FlowShell>
    );
}
