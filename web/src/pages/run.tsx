import { Link } from '@/components/link';
import { router } from '@/lib/router';
import {
    ArrowLeft,
    Ban,
    Check,
    ChevronsDown,
    ChevronsUp,
    ExternalLink,
    FileText,
    ListChecks,
    RotateCcw,
    ServerCog,
    ThumbsDown,
    ThumbsUp,
} from 'lucide-react';
import { useEffect, useMemo, useState } from 'react';
import { RunCanvas, RunHistory } from '@/components/flow/canvas/lazy';
import { runNodes } from '@/lib/canvas/run-graph';
import { ArtifactsTab, useArtifactCount } from '@/components/flow/artifacts';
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

/** matrix children shown as chips at a time */
const CHIPS_PAGE = 12;

const LIVE = ['QUEUED', 'RUNNING', 'WAITING_APPROVAL'];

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
            {step.runner && (
                <p
                    className="flex items-center gap-1.5 text-sm text-muted-foreground"
                    data-test="step-runner"
                >
                    <ServerCog className="size-4" /> Ran on{' '}
                    <span className="font-medium text-foreground">
                        {step.runner}
                    </span>
                </p>
            )}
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
                    <SheetContent className="scroll-thin w-full overflow-y-auto sm:max-w-xl">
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
    const [tab, setTab] = useState<'steps' | 'artifacts'>('steps');
    const artifactCount = useArtifactCount(run.id);
    const step = steps.find((s) => s.key === picked) ?? null;
    const reason = owner ? undefined : OWNER_ONLY_REASON;
    const group = useMemo(
        () =>
            runNodes(steps).find(
                (g) => g.key === picked || g.children.some((c) => c.key === picked),
            ),
        [steps, picked],
    );
    const siblings = group?.children ?? [];
    const [chips, setChips] = useState({ of: '', shown: CHIPS_PAGE });
    // a different matrix step starts at the first page again
    const shown = chips.of === group?.id ? chips.shown : CHIPS_PAGE;
    // failed runs first: the ones to look at must not be on page 3
    const ordered = useMemo(
        () => [
            ...siblings.filter((c) => stateKey(c.state) === 'FAILED'),
            ...siblings.filter((c) => stateKey(c.state) !== 'FAILED'),
        ],
        [siblings],
    );
    const visible = ordered.slice(0, shown);
    const chosen = ordered.find((c) => c.key === picked);

    if (chosen && !visible.includes(chosen)) {
        visible.push(chosen);
    }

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

            <div
                role="tablist"
                aria-label="Run"
                className="flex gap-1 border-b"
                data-test="run-tabs"
            >
                {(
                    [
                        ['steps', 'Steps', ListChecks, null],
                        ['artifacts', 'Artifacts', FileText, artifactCount],
                    ] as const
                ).map(([id, label, Icon, count]) => (
                    <button
                        key={id}
                        type="button"
                        role="tab"
                        id={`run-tab-${id}`}
                        aria-selected={tab === id}
                        onClick={() => setTab(id)}
                        data-test={`run-tab-${id}`}
                        className={cn(
                            'inline-flex items-center gap-1.5 border-b-2 border-transparent px-3 py-2 text-sm',
                            tab === id
                                ? 'border-[#f38a35] font-medium'
                                : 'text-muted-foreground',
                        )}
                    >
                        <Icon className="size-4" /> {label}
                        {count !== null && count > 0 && (
                            <span className="rounded-full bg-muted px-1.5 text-xs">
                                {count}
                            </span>
                        )}
                    </button>
                ))}
            </div>
            {tab === 'artifacts' && <ArtifactsTab run={run.id} />}
            {tab === 'steps' && (
                <>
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
                <div
                    className="grid gap-4 lg:grid-cols-[minmax(0,1.15fr)_minmax(0,1fr)] lg:items-start"
                    data-test="run-split"
                >
                    <div
                        className="order-2 flex min-h-0 flex-col gap-2 lg:sticky lg:top-4 lg:order-1 lg:self-start"
                        data-test="run-graph-col"
                    >
                        <div className="h-[22rem] min-h-0 lg:h-[calc(100dvh-2rem)] lg:max-h-[56rem] lg:min-h-[24rem]">
                            <RunCanvas
                                steps={steps}
                                picked={picked}
                                onPick={setPicked}
                            />
                        </div>
                    </div>
                    <div
                        className="order-1 flex min-h-0 flex-col gap-3 lg:order-2"
                        data-test="run-detail-col"
                    >
                        <RunHistory
                            steps={steps}
                            picked={picked}
                            onPick={setPicked}
                        />
                        {siblings.length > 1 && (
                            <div
                                className="flex flex-wrap items-center gap-1.5"
                                data-test="matrix-children"
                            >
                                <span className="text-sm text-muted-foreground">
                                    {siblings.length} runs of {group?.id}:
                                </span>
                                {visible.map((c) => (
                                    <button
                                        key={c.key}
                                        type="button"
                                        aria-pressed={picked === c.key}
                                        onClick={() => setPicked(c.key)}
                                        className={cn(
                                            'inline-flex items-center gap-1.5 rounded-full border bg-card px-2.5 py-1 font-mono text-xs',
                                            picked === c.key && 'ring-2 ring-[#f38a35]',
                                        )}
                                    >
                                        <StateBadge state={c.state} />
                                        {c.key.slice(c.key.indexOf('[') + 1, -1) || c.key}
                                    </button>
                                ))}
                                {ordered.length > visible.length && (
                                    <Button
                                        size="sm"
                                        variant="outline"
                                        className="rounded-full"
                                        data-test="chips-more"
                                        onClick={() =>
                                            setChips({
                                                of: group?.id ?? '',
                                                shown: shown + CHIPS_PAGE,
                                            })
                                        }
                                    >
                                        <ChevronsDown className="size-4" /> Show all{' '}
                                        {ordered.length}
                                    </Button>
                                )}
                                {shown > CHIPS_PAGE && (
                                    <Button
                                        size="sm"
                                        variant="ghost"
                                        className="rounded-full"
                                        onClick={() =>
                                            setChips({
                                                of: group?.id ?? '',
                                                shown: CHIPS_PAGE,
                                            })
                                        }
                                    >
                                        <ChevronsUp className="size-4" /> Show fewer
                                    </Button>
                                )}
                            </div>
                        )}
                        {step && (
                            <StepPanel key={step.key} run={run} step={step} />
                        )}
                    </div>
                </div>
            )}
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
    useFlowLive(['flow.runs', 'flow.jobs'], { only: ['run'], enabled: live });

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
