import { Link } from '@/components/link';
import { router } from '@/lib/router';
import {
    ArrowLeft,
    Ban,
    Check,
    ChevronRight,
    ExternalLink,
    RotateCcw,
    ThumbsDown,
    ThumbsUp,
} from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import {
    Boundary,
    ConfirmDialog,
    fAgo,
    fDuration,
    FlowShell,
    fWhen,
    StateBadge,
    stateKey,
    useFlowLive,
    useOwner,
} from '@/components/flow/flow-ui';
import { JobBody, JobLog } from '@/components/flow/job-detail';
import type { Answer, Run, StepRun } from '@/components/flow/types';
import { num } from '@/components/flow/types';
import { Callout } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import {
    Sheet,
    SheetContent,
    SheetDescription,
    SheetHeader,
    SheetTitle,
} from '@/components/ui/sheet';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { cn } from '@/lib/utils';
import flow from '@/lib/routes';

const LIVE = ['QUEUED', 'RUNNING', 'WAITING_APPROVAL'];

const EDGE: Record<string, string> = {
    SUCCEEDED: 'border-green-600/60',
    RUNNING: 'border-sky-500/70',
    FAILED: 'border-red-600/70',
    WAITING_APPROVAL: 'border-amber-500/80',
    WAITING: 'border-dashed',
    SKIPPED: 'border-dashed opacity-70',
    CANCELLED: 'border-dashed opacity-70',
};

/** Steps in columns by depth: a step sits one column right of the deepest step it needs */
function layout(steps: StepRun[]): StepRun[][] {
    const byStep = new Map<string, StepRun[]>();

    for (const s of steps) {
        byStep.set(s.step ?? s.key, [
            ...(byStep.get(s.step ?? s.key) ?? []),
            s,
        ]);
    }

    const depth = new Map<string, number>();
    const of = (id: string, seen: string[] = []): number => {
        if (depth.has(id)) {
            return depth.get(id) ?? 0;
        }

        const needs = byStep.get(id)?.[0]?.needs ?? [];
        const d = seen.includes(id)
            ? 0
            : needs.length === 0
              ? 0
              : 1 + Math.max(...needs.map((n) => of(n, [...seen, id])));
        depth.set(id, d);

        return d;
    };
    const columns: StepRun[][] = [];

    for (const s of steps) {
        const d = of(s.step ?? s.key);
        (columns[d] ??= []).push(s);
    }

    return columns.filter(Boolean);
}

function StepCard({
    step,
    selected,
    onPick,
}: {
    step: StepRun;
    selected: boolean;
    onPick: () => void;
}) {
    const key = stateKey(step.state);

    return (
        <button
            type="button"
            onClick={onPick}
            aria-pressed={selected}
            data-test={`step-${step.key}`}
            className={cn(
                'flex w-52 flex-col gap-1.5 rounded-xl border-2 bg-card p-3 text-left text-sm transition-shadow hover:shadow-md',
                EDGE[key] ?? '',
                selected && 'ring-2 ring-[#f38a35]',
            )}
        >
            <span className="truncate font-medium">{step.key}</span>
            <StateBadge state={step.state} />
            {(step.needs?.length ?? 0) > 0 && (
                <span className="truncate text-xs text-muted-foreground">
                    needs {step.needs?.join(', ')}
                </span>
            )}
        </button>
    );
}

function Graph({
    steps,
    picked,
    onPick,
}: {
    steps: StepRun[];
    picked: string | null;
    onPick: (key: string) => void;
}) {
    const columns = useMemo(() => layout(steps), [steps]);

    return (
        <div
            className="overflow-x-auto rounded-xl border bg-muted/30 p-4"
            data-test="step-graph"
        >
            <div className="flex w-max items-start gap-2">
                {columns.map((col, i) => (
                    <div key={i} className="flex items-start gap-2">
                        {i > 0 && (
                            <ChevronRight
                                className="mt-6 size-5 shrink-0 text-muted-foreground"
                                aria-hidden
                            />
                        )}
                        <div className="flex flex-col gap-3">
                            {col.map((s) => (
                                <StepCard
                                    key={s.key}
                                    step={s}
                                    selected={picked === s.key}
                                    onPick={() => onPick(s.key)}
                                />
                            ))}
                        </div>
                    </div>
                ))}
            </div>
        </div>
    );
}

function StepPanel({ run, step }: { run: Run; step: StepRun }) {
    const owner = useOwner();
    const [job, setJob] = useState(false);
    const key = stateKey(step.state);
    const answer = (reject: boolean) =>
        router.post(
            flow.pipelines.runs.approve.url({ id: run.id }),
            { step: step.key, paramsHash: run.paramsHash ?? '', reject },
            { preserveScroll: true, only: ['run'] },
        );
    const reason = owner ? undefined : OWNER_ONLY_REASON;

    return (
        <section
            className="flex flex-col gap-3 rounded-xl border bg-card p-4"
            data-test="step-panel"
        >
            <div className="flex flex-wrap items-center gap-2">
                <h2 className="text-base font-medium">{step.key}</h2>
                <StateBadge state={step.state} />
                {step.jobId && (
                    <Button
                        size="sm"
                        variant="outline"
                        className="ml-auto"
                        onClick={() => setJob(true)}
                    >
                        <ExternalLink className="size-4" /> Open the job
                    </Button>
                )}
            </div>
            <p className="text-sm text-muted-foreground">
                {num(step.startedAt) > 0
                    ? `Started ${fAgo(step.startedAt)}`
                    : 'Not started'}
                {num(step.finishedAt) > 0 &&
                    ` · took ${fDuration(num(step.finishedAt) - num(step.startedAt))}`}
                {step.approvedBy && ` · approved by ${step.approvedBy}`}
            </p>
            {key === 'WAITING_APPROVAL' && (
                <Callout tone="warn" title="Waiting for approval">
                    <p>
                        The approval is tied to this run’s parameters. Nothing
                        runs until the owner approves.
                    </p>
                    <div className="mt-2 flex gap-2">
                        <Button
                            size="sm"
                            disabled={!owner}
                            title={reason}
                            onClick={() => answer(false)}
                        >
                            <ThumbsUp className="size-4" /> Approve
                        </Button>
                        <Button
                            size="sm"
                            variant="outline"
                            disabled={!owner}
                            title={reason}
                            onClick={() => answer(true)}
                        >
                            <ThumbsDown className="size-4" /> Reject
                        </Button>
                    </div>
                </Callout>
            )}
            {step.error && (
                <Callout tone="error" title="Error">
                    <p className="font-mono text-xs break-words">
                        {step.error}
                    </p>
                </Callout>
            )}
            {step.outputs && Object.keys(step.outputs).length > 0 && (
                <dl className="text-sm">
                    <dt className="font-medium">Outputs</dt>
                    {Object.entries(step.outputs).map(([k, v]) => (
                        <dd key={k} className="flex gap-2">
                            <span className="text-muted-foreground">{k}</span>
                            <code className="font-mono text-xs">{v}</code>
                        </dd>
                    ))}
                </dl>
            )}
            {step.jobId && <JobLog id={step.jobId} />}
            {step.jobId && (
                <Sheet open={job} onOpenChange={setJob}>
                    <SheetContent className="w-full overflow-y-auto sm:max-w-xl">
                        <SheetHeader>
                            <SheetTitle>Job of {step.key}</SheetTitle>
                            <SheetDescription>
                                Spec, attempts and logs.
                            </SheetDescription>
                        </SheetHeader>
                        <div className="px-4 pb-6">
                            {job && (
                                <JobBody
                                    id={step.jobId}
                                    onChanged={() =>
                                        router.reload({ only: ['run'] })
                                    }
                                />
                            )}
                        </div>
                    </SheetContent>
                </Sheet>
            )}
        </section>
    );
}

function View({ run }: { run: Run }) {
    const owner = useOwner();
    const steps = run.steps ?? [];
    const state = stateKey(run.state);
    const attention = steps.find((s) =>
        ['WAITING_APPROVAL', 'FAILED', 'RUNNING'].includes(stateKey(s.state)),
    );
    const [picked, setPicked] = useState<string | null>(
        attention?.key ?? steps[0]?.key ?? null,
    );
    const [cancel, setCancel] = useState(false);
    const step = steps.find((s) => s.key === picked) ?? null;
    const reason = owner ? undefined : OWNER_ONLY_REASON;

    // a run that was empty when the page came: pick a step once there is one
    useEffect(() => {
        if (picked === null && steps[0]) {
            setPicked(steps[0].key);
        }
    }, [picked, steps]);

    return (
        <>
            <div className="flex flex-wrap items-center gap-3">
                <StateBadge state={run.state} />
                <span className="text-sm text-muted-foreground">
                    {run.trigger || 'manual'} · started {fWhen(run.createdAt)} (
                    {fAgo(run.createdAt)})
                    {run.startedBy && ` by ${run.startedBy}`}
                </span>
                <div className="ml-auto flex gap-2">
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={!owner || state !== 'FAILED'}
                        title={reason}
                        onClick={() =>
                            router.post(
                                flow.pipelines.runs.rerun.url({ id: run.id }),
                                {},
                                { preserveScroll: true, only: ['run'] },
                            )
                        }
                    >
                        <RotateCcw className="size-4" /> Re-run failed
                    </Button>
                    <Button
                        size="sm"
                        variant="outline"
                        disabled={!owner || !LIVE.includes(state)}
                        title={reason}
                        onClick={() => setCancel(true)}
                    >
                        <Ban className="size-4" /> Cancel run
                    </Button>
                </div>
            </div>
            <ConfirmDialog
                open={cancel}
                onOpenChange={setCancel}
                title="Cancel this run?"
                confirm="Cancel the run"
                icon={<Ban className="size-4" />}
                onConfirm={() =>
                    router.post(
                        flow.pipelines.runs.cancel.url({ id: run.id }),
                        {},
                        { preserveScroll: true, only: ['run'] },
                    )
                }
            >
                Steps that are running are told to stop; steps that haven’t
                started won’t.
            </ConfirmDialog>

            {run.params && Object.keys(run.params).length > 0 && (
                <p className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
                    {Object.entries(run.params).map(([k, v]) => (
                        <span key={k}>
                            <span className="text-muted-foreground">{k}:</span>{' '}
                            <code className="font-mono text-xs">
                                {v || '""'}
                            </code>
                        </span>
                    ))}
                </p>
            )}

            {steps.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                    No steps yet; Flow is planning this run.
                </p>
            ) : (
                <Graph steps={steps} picked={picked} onPick={setPicked} />
            )}
            {step && <StepPanel key={step.key} run={run} step={step} />}
            {run.outputs && Object.keys(run.outputs).length > 0 && (
                <Callout tone="ok" icon={Check} title="Run outputs">
                    {Object.entries(run.outputs).map(([k, v]) => (
                        <p key={k} className="font-mono text-xs">
                            {k} = {v}
                        </p>
                    ))}
                </Callout>
            )}
        </>
    );
}

export default function FlowRun({
    id,
    run,
}: {
    id: string;
    run?: Answer<Run>;
}) {
    const live =
        run !== undefined &&
        !('error' in (run as object)) &&
        LIVE.includes(stateKey((run as Run).state));
    // a run in progress, every 5 s (its steps' logs ask Flow every 2 s on their own)
    useFlowLive(['flow.runs'], { only: ['run'], enabled: live });

    const known = run && !('error' in (run as object)) ? (run as Run) : null;

    return (
        <FlowShell
            title={
                known ? `${known.pipeline} #${known.number}` : 'Pipeline run'
            }
            description={`Run ${id}`}
            actions={
                <Button variant="outline" asChild>
                    <Link
                        href={
                            known
                                ? flow.pipelines.show.url({
                                      name: known.pipeline ?? '',
                                  })
                                : flow.pipelines.index()
                        }
                    >
                        <ArrowLeft className="size-4" />{' '}
                        {known ? 'The pipeline' : 'Pipelines'}
                    </Link>
                </Button>
            }
            ownerWhat="approve, re-run or cancel runs"
        >
            <Boundary data={run}>{(r) => <View key={r.id} run={r} />}</Boundary>
        </FlowShell>
    );
}
