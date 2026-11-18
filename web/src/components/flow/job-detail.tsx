/*
 * One job as Flow knows it (Jobs/Get through the admin): its spec, payload, attempts and outputs. Used by the Jobs
 * sheet and by a pipeline run's steps (live logs: asked again every 2 s while the job is pending or running).
 */
import { router } from '@/lib/router';
import {
    Ban,
    Eraser,
    Hourglass,
    RotateCcw,
    ServerCrash,
    Terminal,
    WifiOff,
} from 'lucide-react';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import {
    flowJson,
    StateBadge,
    stateKey,
    useOwner,
    ConfirmDialog,
    fAgo,
    fDuration,
    fWhen,
} from '@/components/flow/flow-ui';
import type { FlowError, JobDetail } from '@/components/flow/types';
import { num } from '@/components/flow/types';
import { Callout } from '@/components/network-ui';
import { Button } from '@/components/ui/button';
import { Skeleton } from '@/components/ui/skeleton';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { LogSteps, type LogStatus } from '@/components/flow/log-steps';
import { tailOf } from '@/lib/actions';
import { liveHub, registerWatcher } from '@/lib/live';
import flow from '@/lib/routes';

const LIVE = ['PENDING', 'RUNNING', 'RETRYING'];

/** A live chunk added to the newest attempt's log (the "Set up job" section stays whole under the 64 KB tail) */
export function appendLog(d: JobDetail | null, text: string): JobDetail | null {
    const attempts = d?.attempts ?? [];

    if (!d || attempts.length === 0) {
        return d;
    }

    const last = attempts.length - 1;
    const next = [...attempts];

    next[last] = { ...next[last], outputText: tailOf((next[last].outputText ?? '') + text) };

    return { ...d, attempts: next };
}

/** The job, asked again every 2 s while it is live (`poll`) */
export function useJob(id: string | null, poll = true) {
    const [detail, setDetail] = useState<JobDetail | null>(null);
    const [failure, setFailure] = useState<FlowError | null>(null);

    const load = useCallback(async () => {
        if (!id) {
            return;
        }

        try {
            const r = await flowJson<JobDetail & FlowError>(
                flow.jobs.detail.url({ id }),
            );

            if (r.ok) {
                setDetail(r.data);
                setFailure(null);
            } else {
                setFailure({
                    error: r.data.error ?? 'Flow didn’t answer.',
                    offline: r.data.offline === true,
                });
            }
        } catch {
            setFailure({ error: 'The admin didn’t answer.', offline: true });
        }
    }, [id]);

    useEffect(() => {
        setDetail(null);
        setFailure(null);
        void load();
    }, [load]);

    const live = detail !== null && LIVE.includes(stateKey(detail.job.state));
    const [socket, setSocket] = useState(liveHub().state());

    useEffect(() => liveHub().onState(setSocket), []);

    // a running job: its log chunks are appended as they come (flow.logs:<id>), and a state change of this job reads
    // the job again; no read per chunk. A read replaces the log, so nothing is shown twice.
    useEffect(() => {
        if (!id || !live) {
            return;
        }

        let timer: ReturnType<typeof setTimeout> | null = null;
        const unregister = registerWatcher();
        const stop = liveHub().watch([`flow.logs:${id}`, 'flow.jobs'], (topic, event) => {
            const body = event?.payload.length
                ? (JSON.parse(new TextDecoder().decode(event.payload)) as { id?: string; text?: string })
                : {};

            if (topic.startsWith('flow.logs:')) {
                if (body.text) {
                    setDetail((d) => appendLog(d, body.text ?? ''));
                }
            } else if (body.id === id && timer === null) {
                timer = setTimeout(() => {
                    timer = null;
                    void load();
                }, 250);
            }
        });

        return () => {
            stop();
            unregister();
            if (timer !== null) clearTimeout(timer);
        };
    }, [id, live, load]);

    // a safety read (every 10 s on the live line, every 2 s while it is down)
    useEffect(() => {
        if (!poll || !live) {
            return;
        }

        const t = setInterval(() => void load(), socket === 'ws' ? 10_000 : 2000);

        return () => clearInterval(t);
    }, [poll, live, load, socket]);

    return { detail, failure, reload: load, live };
}

function Row({ k, children }: { k: string; children: React.ReactNode }) {
    return (
        <div className="flex gap-3 py-1 text-sm">
            <dt className="w-28 shrink-0 text-muted-foreground">{k}</dt>
            <dd className="min-w-0 flex-1 break-words">{children}</dd>
        </div>
    );
}

export function Mono({
    children,
    className = '',
    follow = false,
}: {
    children: React.ReactNode;
    className?: string;
    /** a growing log: stay at the bottom, but only while the reader is already there */
    follow?: boolean;
}) {
    const ref = useRef<HTMLPreElement>(null);
    const atBottom = useRef(true);

    useLayoutEffect(() => {
        const el = ref.current;

        if (follow && el && atBottom.current) {
            el.scrollTop = el.scrollHeight;
        }
    }, [follow, children]);

    return (
        <pre
            ref={ref}
            onScroll={
                follow
                    ? (e) => {
                          const el = e.currentTarget;

                          atBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24;
                      }
                    : undefined
            }
            className={`scroll-thin max-h-72 overflow-auto rounded-lg border bg-muted/60 p-3 font-mono text-xs leading-relaxed break-words whitespace-pre-wrap ${className}`}
        >
            {children}
        </pre>
    );
}

function pretty(text: string, json: boolean): string {
    if (!json) {
        return text;
    }

    try {
        return JSON.stringify(JSON.parse(text), null, 2);
    } catch {
        return text;
    }
}

/** The output tail of the newest attempt, as a terminal (live logs of a running step) */
export function JobLog({ id }: { id: string }) {
    const { detail, failure, live } = useJob(id);
    const last = detail?.attempts?.at(-1);

    if (failure) {
        return (
            <p className="text-xs text-muted-foreground">
                Log unavailable: {failure.error}
            </p>
        );
    }

    if (!detail) {
        return <Skeleton className="h-16 w-full" />;
    }

    return (
        <div className="flex flex-col gap-1">
            <p className="flex items-center gap-1.5 text-xs text-muted-foreground">
                <Terminal className="size-3.5" />{' '}
                {live ? 'Live log, every 2 seconds' : 'Log'}
                {last?.runner && ` · ${last.runner}`}
            </p>
            <LogSteps
                text={last?.outputText}
                status={statusOf(stateKey(detail.job.state), live)}
                follow
                plainClass="max-h-48 bg-neutral-950 text-neutral-100"
                empty={live ? 'Waiting for the first line…' : 'No output.'}
            />
        </div>
    );
}

/** how a job is doing, for the step rows of its log */
const statusOf = (state: string, live: boolean): LogStatus =>
    live ? 'running' : state === 'FAILED' || state === 'DEAD' ? 'failed' : 'done';

/** An attempt's log: its "Set up job" step first (collapsed), then each group of the runner's output as a step row */
function AttemptLog({
    text,
    status,
}: {
    text?: string | null;
    status: LogStatus;
}) {
    return <LogSteps text={text} status={status} plainClass="max-h-48" follow />;
}

export function JobBody({
    id,
    onChanged,
}: {
    id: string;
    onChanged?: () => void;
}) {
    const owner = useOwner();
    const { detail, failure, reload } = useJob(id);
    const [confirm, setConfirm] = useState<'cancel' | 'delete' | null>(null);

    if (failure) {
        return (
            <Callout
                tone={failure.offline ? 'warn' : 'error'}
                icon={failure.offline ? WifiOff : ServerCrash}
                title={
                    failure.offline
                        ? 'Flow is offline'
                        : 'Couldn’t load this job'
                }
            >
                <p>{failure.error}</p>
                <Button
                    size="sm"
                    variant="outline"
                    className="mt-2 self-start"
                    onClick={() => void reload()}
                >
                    <RotateCcw className="size-4" /> Try again
                </Button>
            </Callout>
        );
    }

    if (!detail) {
        return (
            <div className="flex flex-col gap-3" aria-busy="true">
                <Skeleton className="h-6 w-1/2" />
                <Skeleton className="h-24 w-full" />
                <Skeleton className="h-32 w-full" />
            </div>
        );
    }

    const { job, attempts = [] } = detail;
    const spec = job.spec ?? {};
    const state = stateKey(job.state);
    const can = {
        retry: ['FAILED', 'CANCELLED'].includes(state),
        cancel: ['PENDING', 'RUNNING', 'RETRYING'].includes(state),
    };
    const done = () => {
        void reload();
        onChanged?.();
    };
    const post = (url: string, method: 'post' | 'delete') =>
        router.visit(url, {
            method,
            preserveScroll: true,
            preserveState: true,
            only: ['jobs', 'run'],
            onSuccess: done,
        });
    const reason = owner ? undefined : OWNER_ONLY_REASON;

    return (
        <div className="flex flex-col gap-5" data-test="job-detail">
            <div className="flex flex-wrap items-center gap-2">
                <StateBadge state={job.state} />
                <span className="font-mono text-xs text-muted-foreground">
                    {job.id}
                </span>
            </div>

            <div className="flex flex-wrap gap-2">
                <Button
                    size="sm"
                    variant="outline"
                    disabled={!owner || !can.retry}
                    title={reason}
                    onClick={() =>
                        post(flow.jobs.retry.url({ id: job.id }), 'post')
                    }
                >
                    <RotateCcw className="size-4" /> Retry
                </Button>
                <Button
                    size="sm"
                    variant="outline"
                    disabled={!owner || !can.cancel}
                    title={reason}
                    onClick={() => setConfirm('cancel')}
                >
                    <Ban className="size-4" /> Cancel
                </Button>
                <Button
                    size="sm"
                    variant="outline"
                    disabled={!owner}
                    title={reason}
                    onClick={() => setConfirm('delete')}
                >
                    <Eraser className="size-4" /> Delete
                </Button>
            </div>
            <ConfirmDialog
                open={confirm === 'cancel'}
                onOpenChange={(o) => !o && setConfirm(null)}
                title="Cancel this job?"
                confirm="Cancel the job"
                icon={<Ban className="size-4" />}
                onConfirm={() =>
                    post(flow.jobs.cancel.url({ id: job.id }), 'post')
                }
            >
                A pending job is dropped; a running one is told to stop.
            </ConfirmDialog>
            <ConfirmDialog
                open={confirm === 'delete'}
                onOpenChange={(o) => !o && setConfirm(null)}
                title="Delete this job?"
                confirm="Delete the job"
                icon={<Eraser className="size-4" />}
                onConfirm={() =>
                    post(flow.jobs.destroy.url({ id: job.id }), 'delete')
                }
            >
                The job and its attempts are removed from Flow. This can’t be
                undone.
            </ConfirmDialog>

            {job.lastError && (
                <Callout tone="error" title="Last error">
                    <p className="font-mono text-xs break-words whitespace-pre-wrap">
                        {job.lastError}
                    </p>
                </Callout>
            )}

            <section>
                <h3 className="mb-1 text-sm font-semibold">Spec</h3>
                <dl>
                    <Row k="Name">{spec.name}</Row>
                    <Row k="Queue">{spec.queue || 'default'}</Row>
                    {(spec.tags?.length ?? 0) > 0 && (
                        <Row k="Tags">{spec.tags?.join(', ')}</Row>
                    )}
                    {(spec.runsOn?.length ?? 0) > 0 && (
                        <Row k="Runs on">{spec.runsOn?.join(', ')}</Row>
                    )}
                    <Row k="Attempts">
                        {job.attempts ?? 0} of {spec.maxAttempts ?? 5}
                    </Row>
                    <Row k="Timeout">{spec.timeoutS ?? 300} s</Row>
                    <Row k="Created">
                        {fWhen(job.createdAt)} ({fAgo(job.createdAt)})
                    </Row>
                    {num(job.waitMs) > 0 && (
                        <Row k="Waited">
                            {fDuration(num(job.waitMs))} before it started
                        </Row>
                    )}
                    {num(job.nextTryAt) > 0 && (
                        <Row k="Next try">{fWhen(job.nextTryAt)}</Row>
                    )}
                    {job.pipelineRun && (
                        <Row k="Pipeline">
                            run {job.pipelineRun.slice(-6)} · step{' '}
                            {job.pipelineStep}
                        </Row>
                    )}
                    {job.app && <Row k="From app">{job.app}</Row>}
                </dl>
            </section>

            <section>
                <h3 className="mb-1 text-sm font-semibold">
                    Payload{' '}
                    {detail.payloadText !== null && (
                        <span className="font-normal text-muted-foreground">
                            (
                            {detail.payloadJson
                                ? 'JSON'
                                : spec.contentType || 'text'}
                            )
                        </span>
                    )}
                </h3>
                {detail.payloadText === null ? (
                    <p className="text-sm text-muted-foreground">No payload.</p>
                ) : (
                    <Mono>
                        {pretty(detail.payloadText, detail.payloadJson)}
                    </Mono>
                )}
            </section>

            <section>
                <h3 className="mb-2 text-sm font-semibold">Attempts</h3>
                {attempts.length === 0 ? (
                    <p className="flex items-center gap-2 text-sm text-muted-foreground">
                        <Hourglass className="size-4" /> Not tried yet.
                    </p>
                ) : (
                    <ol className="flex flex-col gap-3 border-l pl-4">
                        {attempts.map((a, i) => (
                            <li
                                key={a.id ?? a.number}
                                className="relative flex flex-col gap-1.5"
                            >
                                <span className="absolute top-1.5 -left-[1.4rem] size-2.5 rounded-full border bg-background" />
                                <div className="flex flex-wrap items-center gap-2 text-sm">
                                    <span className="font-medium">
                                        Attempt {a.number}
                                    </span>
                                    <StateBadge state={a.state} />
                                    <span className="text-muted-foreground">
                                        {a.runner || 'no runner'}
                                    </span>
                                </div>
                                <p className="text-xs text-muted-foreground">
                                    {fWhen(a.startedAt)}
                                    {num(a.endedAt) > 0 &&
                                        ` → ${fWhen(a.endedAt)} (${fDuration(num(a.endedAt) - num(a.startedAt))})`}
                                </p>
                                {a.error && (
                                    <p className="font-mono text-xs break-words text-red-700 dark:text-red-400">
                                        {a.error}
                                    </p>
                                )}
                                <AttemptLog text={a.outputText} status={a.error ? 'failed' : i === attempts.length - 1 ? statusOf(state, LIVE.includes(state)) : 'done'} />
                            </li>
                        ))}
                    </ol>
                )}
            </section>

            <section>
                <h3 className="mb-1 text-sm font-semibold">Outputs</h3>
                {job.outputs && Object.keys(job.outputs).length > 0 ? (
                    <dl>
                        {Object.entries(job.outputs).map(([k, v]) => (
                            <Row key={k} k={k}>
                                <code className="font-mono text-xs">{v}</code>
                            </Row>
                        ))}
                    </dl>
                ) : (
                    <p className="text-sm text-muted-foreground">No outputs.</p>
                )}
            </section>
        </div>
    );
}
