import { Handle, type Node, type NodeProps, Position } from '@xyflow/react';
import {
    Archive,
    Cog,
    Fingerprint,
    GitBranch,
    Globe,
    Grid3x3,
    Hand,
    Rocket,
    TerminalSquare,
    Timer,
    TriangleAlert,
} from 'lucide-react';
import type { ComponentType } from 'react';
import { StateBadge, stateKey } from '@/components/flow/flow-ui';
import { cn } from '@/lib/utils';

export type StepNodeData = {
    id: string;
    kind: 'job' | 'script' | 'uses';
    /** the job name, `uses` name or shell */
    sub: string;
    approval: boolean;
    /** number of matrix keys (editor) */
    matrix: number;
    errors: string[];
    /** run view only */
    state?: string;
    counts?: string;
    duration?: string;
    live?: boolean;
    [key: string]: unknown;
};

export type StepFlowNode = Node<StepNodeData, 'step'>;

export const ICONS: Record<string, ComponentType<{ className?: string }>> = {
    job: Cog,
    script: TerminalSquare,
    checkout: GitBranch,
    tar: Archive,
    sha256: Fingerprint,
    release: Rocket,
    http: Globe,
    'wait-http': Timer,
};

/** The border that says what a run step is doing (the run view) */
export const STATE_EDGE: Record<string, string> = {
    SUCCEEDED: 'border-green-600/70',
    RUNNING: 'border-sky-500/80',
    FAILED: 'border-red-600/80',
    WAITING_APPROVAL: 'border-amber-500/90',
    WAITING: 'border-dashed',
    QUEUED: 'border-dashed',
    SKIPPED: 'border-dashed opacity-70',
    CANCELLED: 'border-dashed opacity-70',
};

/** One step as a card: its id, what it runs, and its flags. The editor and the run view draw the same card. */
export function StepNode({ data, selected }: NodeProps<StepFlowNode>) {
    const Icon =
        data.kind === 'uses'
            ? (ICONS[data.sub] ?? Cog)
            : (ICONS[data.kind] ?? Cog);
    const key = stateKey(data.state);
    const failed = data.errors.length > 0;

    return (
        <div
            data-test={`node-${data.id}`}
            data-kind={data.kind}
            data-state={key ? key.toLowerCase() : undefined}
            data-invalid={failed || undefined}
            className={cn(
                'flex w-52 flex-col gap-1.5 rounded-xl border-2 bg-card p-3 text-left text-base shadow-sm transition-shadow hover:shadow-md',
                key ? (STATE_EDGE[key] ?? '') : 'border-border',
                failed && 'border-red-600',
                selected && 'ring-2 ring-[#f38a35]',
            )}
        >
            <Handle
                type="target"
                position={Position.Left}
                className="!size-3 !border-2 !border-background !bg-muted-foreground"
            />
            <div className="flex items-center gap-2">
                <Icon className="size-5 shrink-0 text-muted-foreground" />
                <span className="truncate text-base font-semibold">
                    {data.id}
                </span>
                {failed && (
                    <TriangleAlert
                        className="ml-auto size-4 shrink-0 text-red-600"
                        aria-label={`${data.errors.length} problem${data.errors.length === 1 ? '' : 's'}`}
                    />
                )}
            </div>
            <span className="truncate font-mono text-sm text-muted-foreground">
                {data.sub ||
                    (data.kind === 'job' && data.state === undefined
                        ? 'no job yet'
                        : '')}
            </span>
            {(data.approval || data.matrix > 0) && (
                <span className="flex flex-wrap gap-1 text-xs">
                    {data.approval && (
                        <span className="inline-flex items-center gap-1 rounded-full bg-amber-500/15 px-2 py-0.5 font-medium text-amber-900 dark:text-amber-200">
                            <Hand className="size-3" /> approval
                        </span>
                    )}
                    {data.matrix > 0 && (
                        <span className="inline-flex items-center gap-1 rounded-full bg-sky-500/15 px-2 py-0.5 font-medium text-sky-900 dark:text-sky-200">
                            <Grid3x3 className="size-3" /> matrix
                        </span>
                    )}
                </span>
            )}
            {data.state !== undefined && (
                <span className="flex flex-col items-start gap-1">
                    <StateBadge state={data.state} />
                    {data.counts && (
                        <span className="text-xs text-muted-foreground">
                            {data.counts}
                        </span>
                    )}
                    {data.duration && (
                        <span className="text-xs text-muted-foreground tabular-nums">
                            {data.live ? 'running ' : 'took '}
                            {data.duration}
                        </span>
                    )}
                </span>
            )}
            <Handle
                type="source"
                position={Position.Right}
                className="!size-3 !border-2 !border-background !bg-muted-foreground"
            />
        </div>
    );
}

export const nodeTypes = { step: StepNode };
