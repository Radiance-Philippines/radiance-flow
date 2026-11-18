import { GripVertical, Hand, RotateCcw, Cog } from 'lucide-react';
import { useState } from 'react';
import { ICONS } from '@/components/flow/canvas/step-node';
import type { RunnerJobs } from '@/lib/runner-jobs';
import { Skeleton } from '@/components/ui/skeleton';
import { ToggleGroup, ToggleGroupItem } from '@/components/ui/toggle-group';
import {
    COMMON_STEPS,
    type NewStep,
    type Shell,
    SHELLS,
} from '@/lib/canvas/yaml-graph';
import { cn } from '@/lib/utils';

export const DRAG_TYPE = 'application/x-flow-step';

/** What a palette item carries: a new step, or an approval to put on a step */
export type Dropped = NewStep | { type: 'approval' };

const HINT: Record<string, string> = {
    job: 'An allow-listed job a runner takes',
    script: 'Your own script, in a sandbox',
    checkout: 'Fetch a commit of a repo',
    tar: 'Pack a folder as tar.gz',
    sha256: 'Hash files',
    release: 'A GitHub Release with files',
    http: 'One HTTP request',
    'wait-http': 'Wait until a URL answers',
    approval: 'Needs a person’s OK before it runs',
};

function Item({
    kind,
    title,
    disabled,
    dropped,
    onAdd,
    touch,
    children,
    label,
    hint,
}: {
    /** the item's own words and tooltip (a runner job), instead of the kind's */
    label?: string;
    hint?: string;
    kind: string;
    title: string;
    disabled: boolean;
    dropped: Dropped;
    onAdd: (what: Dropped) => void;
    touch: boolean;
    children?: React.ReactNode;
}) {
    const Icon = ICONS[kind] ?? Hand;

    return (
        <li>
            <button
                type="button"
                draggable={!disabled && !touch}
                disabled={disabled}
                data-test={`palette-${label ?? kind}`}
                title={hint ?? HINT[kind]}
                onDragStart={(e) => {
                    e.dataTransfer.setData(DRAG_TYPE, JSON.stringify(dropped));
                    e.dataTransfer.effectAllowed = 'copy';
                }}
                onClick={() => onAdd(dropped)}
                className={cn(
                    'flex w-full items-center gap-2 rounded-lg border bg-card px-2.5 py-2 text-left text-sm transition-colors',
                    disabled
                        ? 'cursor-not-allowed opacity-50'
                        : touch
                          ? 'min-h-11 hover:bg-accent'
                          : 'cursor-grab hover:bg-accent active:cursor-grabbing',
                )}
            >
                {!touch && (
                    <GripVertical
                        className="size-3.5 shrink-0 text-muted-foreground"
                        aria-hidden
                    />
                )}
                <Icon className="size-4 shrink-0" />
                <span className="truncate">{title}</span>
            </button>
            {children}
        </li>
    );
}

/**
 * The step kinds, to drag onto the canvas (or press: a step added by a press follows the selected step). Approval is a
 * flag on a step in the YAML (`approval: true`), so its item is dropped onto a step, or pressed with a step selected.
 */
export function Palette({
    disabled,
    onAdd,
    touch = false,
    jobs,
}: {
    /** the job names the runners take, as ready-made steps (the Jobs group); left out: no group */
    jobs?: RunnerJobs & { retry: () => void };
    disabled: boolean;
    onAdd: (what: Dropped) => void;
    /** in a sheet or on a touch screen: no drag handles and no "drop it" words, an item is pressed */
    touch?: boolean;
}) {
    const [shell, setShell] = useState<Shell>('bash');

    return (
        <div className="flex flex-col gap-3" data-test="palette">
            <ul className="flex flex-col gap-1.5" aria-label="Step kinds">
                <Item
                    kind="job"
                    title="Job"
                    disabled={disabled}
                    dropped={{ type: 'job' }}
                    onAdd={onAdd}
                    touch={touch}
                />
                <Item
                    kind="script"
                    title="Script"
                    disabled={disabled}
                    dropped={{ type: 'script', shell }}
                    onAdd={onAdd}
                    touch={touch}
                >
                    <ToggleGroup
                        type="single"
                        size="sm"
                        variant="outline"
                        value={shell}
                        onValueChange={(v) => v && setShell(v as Shell)}
                        aria-label="Shell of the script"
                        className="mt-1 w-full"
                        disabled={disabled}
                    >
                        {SHELLS.map((s) => (
                            <ToggleGroupItem
                                key={s}
                                value={s}
                                className="flex-1 text-xs"
                            >
                                {s}
                            </ToggleGroupItem>
                        ))}
                    </ToggleGroup>
                </Item>
            </ul>
            <p className="text-xs font-medium text-muted-foreground">
                Common steps
            </p>
            <ul className="flex flex-col gap-1.5" aria-label="Common steps">
                {COMMON_STEPS.map((name) => (
                    <Item
                        key={name}
                        kind={name}
                        title={name}
                        disabled={disabled}
                        dropped={{ type: 'uses', name }}
                        onAdd={onAdd}
                    touch={touch}
                    />
                ))}
            </ul>
            {jobs && (
                <>
                    <p className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                        <Cog className="size-3.5" aria-hidden /> Jobs
                    </p>
                    <ul
                        className="flex flex-col gap-1.5"
                        aria-label="Jobs the runners take"
                        data-test="palette-jobs"
                    >
                        {jobs.status === 'loading' && (
                            <li aria-busy>
                                <Skeleton className="h-9 w-full rounded-lg" />
                            </li>
                        )}
                        {jobs.status === 'error' && (
                            <li className="flex flex-col items-start gap-1.5 text-xs text-muted-foreground">
                                The runners can’t be listed.
                                <button
                                    type="button"
                                    onClick={jobs.retry}
                                    className="inline-flex items-center gap-1.5 rounded-lg border px-2 py-1 hover:bg-accent"
                                >
                                    <RotateCcw className="size-3.5" /> Try again
                                </button>
                            </li>
                        )}
                        {jobs.status === 'ready' && jobs.jobs.length === 0 && (
                            <li className="text-xs text-muted-foreground">
                                No runner lists a job yet.
                            </li>
                        )}
                        {jobs.jobs.map((j) => (
                            <Item
                                key={j.name}
                                kind="job"
                                label={j.name}
                                title={j.name}
                                hint={`${j.name} on ${j.runners.join(', ')}${j.labels.length ? ` (${j.labels.join(', ')})` : ''}`}
                                disabled={disabled}
                                dropped={{
                                    type: 'job',
                                    job: j.name,
                                    queue: j.queues[0],
                                    runsOn: j.labels,
                                }}
                                onAdd={onAdd}
                                touch={touch}
                            />
                        ))}
                    </ul>
                </>
            )}
            <p className="text-xs font-medium text-muted-foreground">Gate</p>
            <ul className="flex flex-col gap-1.5" aria-label="Gate">
                <Item
                    kind="approval"
                    title="Approval"
                    disabled={disabled}
                    dropped={{ type: 'approval' }}
                    onAdd={onAdd}
                    touch={touch}
                />
            </ul>
            <p className="text-xs text-muted-foreground">
                {touch
                    ? 'Press an item to add it after the selected step. Approval toggles approval on the selected step.'
                    : 'Drag an item onto the canvas, or select a step and press it. Drop Approval on a step to set approval: true.'}
            </p>
        </div>
    );
}
