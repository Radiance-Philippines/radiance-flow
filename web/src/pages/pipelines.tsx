import { Link } from '@/components/link';
import { router } from '@/lib/router';
import type { ColumnDef } from '@tanstack/react-table';
import { GitBranch, History, PlayCircle, Plus, Workflow } from 'lucide-react';
import { DataTable } from '@/components/data-table';
import {
    fAgo,
    FlowShell,
    StateBadge,
    Unavailable,
    useFlowLive,
    useOwner,
} from '@/components/flow/flow-ui';
import type { Answer, Paged, Pipeline, Run } from '@/components/flow/types';
import { isError } from '@/components/flow/types';
import { Pills } from '@/components/pills';
import { Button } from '@/components/ui/button';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import flow from '@/lib/routes';

/** "Flow" or "owner/repo@9d1c3b7" */
export function sourceOf(p: Pipeline): string {
    return p.source === 'PIPELINE_SOURCE_REPO'
        ? `${p.repo ?? 'repo'}@${(p.sha ?? '').slice(0, 7)}`
        : 'Flow';
}

const PIPELINE_COLUMNS: ColumnDef<Pipeline>[] = [
    {
        id: 'name',
        header: 'Pipeline',
        cell: ({ row }) => (
            <div className="flex min-w-0 flex-col">
                <span className="font-medium">{row.original.name}</span>
                <span className="truncate text-xs text-muted-foreground">
                    {row.original.description}
                </span>
            </div>
        ),
    },
    {
        id: 'source',
        header: 'Source',
        cell: ({ row }) => (
            <span className="inline-flex items-center gap-1.5 text-sm">
                <GitBranch className="size-3.5 text-muted-foreground" />{' '}
                {sourceOf(row.original)}
            </span>
        ),
    },
    {
        id: 'steps',
        header: 'Steps',
        cell: ({ row }) => (row.original.steps ?? []).join(' → ') || '—',
    },
    {
        id: 'updated',
        header: 'Updated',
        cell: ({ row }) =>
            `${fAgo(row.original.updatedAt)}${row.original.updatedBy ? ` by ${row.original.updatedBy}` : ''}`,
    },
];

export const RUN_COLUMNS: ColumnDef<Run>[] = [
    {
        id: 'pipeline',
        header: 'Run',
        cell: ({ row }) => (
            <span className="font-medium">
                {row.original.pipeline} #{row.original.number}
            </span>
        ),
    },
    {
        id: 'state',
        header: 'State',
        cell: ({ row }) => <StateBadge state={row.original.state} />,
    },
    {
        id: 'trigger',
        header: 'Trigger',
        cell: ({ row }) => row.original.trigger || '—',
    },
    {
        id: 'by',
        header: 'Started by',
        cell: ({ row }) => row.original.startedBy || '—',
    },
    {
        id: 'created',
        header: 'Started',
        cell: ({ row }) => fAgo(row.original.createdAt),
    },
    {
        id: 'steps',
        header: 'Steps',
        cell: ({ row }) =>
            `${(row.original.steps ?? []).filter((s) => s.state === 'STEP_STATE_SUCCEEDED').length}/${(row.original.steps ?? []).length}`,
    },
];

export default function FlowPipelines({
    view,
    pipelines,
    runs,
}: {
    view: 'pipelines' | 'runs';
    pipelines?: Answer<Paged<Pipeline>> | null;
    runs?: Answer<Paged<Run>> | null;
}) {
    const owner = useOwner();
    useFlowLive(['flow.runs'], { only: ['runs'], enabled: view === 'runs' });

    const create = owner ? (
        <Button asChild>
            <Link href={flow.pipelines.create()}>
                <Plus className="size-4" /> New pipeline
            </Link>
        </Button>
    ) : (
        <Button disabled title={OWNER_ONLY_REASON}>
            <Plus className="size-4" /> New pipeline
        </Button>
    );

    return (
        <FlowShell
            title="Pipelines"
            description="Jenkins-style runs: steps pass outputs to the next steps. The YAML is the source of truth."
            actions={create}
            ownerWhat="create, edit, run or approve pipelines"
            waiting={(view === 'runs' ? runs : pipelines) === undefined}
        >
            <Pills
                id="flow-pipelines-view"
                label="Pipelines or runs"
                value={view}
                onChange={(v) =>
                    router.get(
                        flow.pipelines.index.url({
                            query: v === 'runs' ? { view: v } : {},
                        }),
                        {},
                        { preserveScroll: true },
                    )
                }
                items={[
                    { value: 'pipelines', title: 'Pipelines', icon: Workflow },
                    { value: 'runs', title: 'All runs', icon: History },
                ]}
            />
            {view === 'pipelines' ? (
                isError(pipelines) ? (
                    <Unavailable answer={pipelines} />
                ) : (
                    <DataTable
                        page={pipelines ?? undefined}
                        only={['pipelines']}
                        columns={PIPELINE_COLUMNS}
                        getRowId={(p) => p.name}
                        searchPlaceholder="Search pipelines…"
                        noun={['pipeline', 'pipelines']}
                        onRowClick={(p) =>
                            router.visit(
                                flow.pipelines.show.url({ name: p.name }),
                            )
                        }
                        empty={
                            <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                                <Workflow className="size-8" />
                                <p className="font-medium text-foreground">
                                    No pipelines yet
                                </p>
                                <p>
                                    Press New pipeline, or push a .flow/*.yml
                                    file to a repo Flow watches.
                                </p>
                            </div>
                        }
                        renderCard={(p) => (
                            <Link
                                href={flow.pipelines.show.url({ name: p.name })}
                                className="flex flex-col gap-1 rounded-xl border bg-card p-3 text-sm"
                            >
                                <span className="font-medium">{p.name}</span>
                                <span className="text-xs text-muted-foreground">
                                    {sourceOf(p)} · {(p.steps ?? []).length}{' '}
                                    steps
                                </span>
                            </Link>
                        )}
                    />
                )
            ) : isError(runs) ? (
                <Unavailable answer={runs} />
            ) : (
                <DataTable
                    page={runs ?? undefined}
                    only={['runs']}
                    columns={RUN_COLUMNS}
                    getRowId={(r) => r.id}
                    search={false}
                    noun={['run', 'runs']}
                    onRowClick={(r) =>
                        router.visit(flow.pipelines.runs.show.url({ id: r.id }))
                    }
                    empty={
                        <div className="flex flex-col items-center gap-2 px-4 py-12 text-center text-sm text-muted-foreground">
                            <PlayCircle className="size-8" />
                            <p className="font-medium text-foreground">
                                No runs yet
                            </p>
                        </div>
                    }
                    renderCard={(r) => (
                        <Link
                            href={flow.pipelines.runs.show.url({ id: r.id })}
                            className="flex flex-col gap-1 rounded-xl border bg-card p-3 text-sm"
                        >
                            <span className="flex items-center justify-between gap-2 font-medium">
                                {r.pipeline} #{r.number}{' '}
                                <StateBadge state={r.state} />
                            </span>
                            <span className="text-xs text-muted-foreground">
                                {r.trigger} · {fAgo(r.createdAt)}
                            </span>
                        </Link>
                    )}
                />
            )}
        </FlowShell>
    );
}
