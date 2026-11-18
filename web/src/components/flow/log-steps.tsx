/*
 * A job's log as GitHub shows it: every `::group::` ... `::endgroup::` is a collapsible step row under the job (status
 * icon, name, duration when the group ended with `› done in 1.2 s`), the lines outside a group are plain text. The
 * "Set up job" section that opens a log stays the SetupStep (see setup-step.tsx).
 */
import { CircleCheck, CircleX, ChevronRight } from 'lucide-react';
import { useMemo } from 'react';
import { Mono } from '@/components/flow/job-detail';
import { SetupStep, splitSetup } from '@/components/flow/setup-step';
import { Spinner } from '@/components/ui/spinner';
import { type LogGroup, parseGroups } from '@/lib/log-groups';

/** how the job the log belongs to is doing */
export type LogStatus = 'running' | 'failed' | 'done';

export type GroupState = 'done' | 'running' | 'failed';

/** closed → done; open while the job runs → running; open when the job failed → failed */
export function groupState(g: LogGroup, job: LogStatus): GroupState {
    if (g.closed) {
        return 'done';
    }

    return job === 'running' ? 'running' : job === 'failed' ? 'failed' : 'done';
}

function Row({ group, job }: { group: LogGroup; job: LogStatus }) {
    const state = groupState(group, job);

    return (
        <details
            // a failed group opens itself; keyed so a reader's own toggling is kept until its state changes
            key={`${group.name}-${state}`}
            open={state === 'failed'}
            className="group rounded-lg border bg-muted/40 text-sm"
            data-test="log-step"
            data-state={state}
        >
            <summary className="flex cursor-pointer list-none items-center gap-2 rounded-lg px-3 py-2 select-none [&::-webkit-details-marker]:hidden">
                <ChevronRight className="size-4 shrink-0 transition-transform group-open:rotate-90" />
                {state === 'running' ? (
                    <Spinner className="size-4 shrink-0 text-sky-500" aria-label="Running" />
                ) : state === 'failed' ? (
                    <CircleX className="size-4 shrink-0 text-red-600 dark:text-red-400" aria-label="Failed" />
                ) : (
                    <CircleCheck className="size-4 shrink-0 text-green-600 dark:text-green-400" aria-label="Done" />
                )}
                <span className="min-w-0 truncate font-medium">{group.name}</span>
                {group.duration && (
                    <span
                        className="ml-auto shrink-0 text-xs text-muted-foreground tabular-nums"
                        data-test="log-step-duration"
                    >
                        {group.duration}
                    </span>
                )}
            </summary>
            <div className="border-t p-2">
                {group.body.trim() === '' ? (
                    <p className="px-1 text-xs text-muted-foreground">No output.</p>
                ) : (
                    <Mono follow={state === 'running'} className="max-h-60 bg-neutral-950 text-neutral-100">
                        {group.body}
                    </Mono>
                )}
            </div>
        </details>
    );
}

/**
 * The log of one attempt: "Set up job" first (as before), then each group as a step row and the plain lines between
 * them. `empty` is what to say when there is nothing at all.
 */
export function LogSteps({
    text,
    status,
    empty,
    plainClass = '',
    follow = false,
}: {
    text: string | null | undefined;
    status: LogStatus;
    empty?: string;
    plainClass?: string;
    follow?: boolean;
}) {
    const { setup, rest } = useMemo(() => splitSetup(text), [text]);
    const parts = useMemo(() => parseGroups(rest), [rest]);
    const blank = !setup && parts.every((p) => p.type === 'text' && p.text.trim() === '');
    const lastText = parts.findLastIndex((p) => p.type === 'text' && p.text.trim() !== '');

    return (
        <div className="flex flex-col gap-1.5" data-test="log-steps">
            {setup && <SetupStep info={setup} />}
            {parts.map((p, i) =>
                p.type === 'group' ? (
                    <Row key={i} group={p} job={status} />
                ) : p.text.trim() === '' ? null : (
                    <Mono key={i} follow={follow && i === lastText} className={plainClass}>
                        {p.text}
                    </Mono>
                ),
            )}
            {blank && empty && (
                <Mono follow={follow} className={plainClass}>
                    {empty}
                </Mono>
            )}
        </div>
    );
}
