import { router } from '@/lib/router';
import {
    Check,
    Cpu,
    EllipsisVertical,
    Globe,
    KeyRound,
    Pause,
    Play,
    Radio,
    Server,
    Trash2,
    UserX,
    Waves,
} from 'lucide-react';
import type { ComponentType } from 'react';
import { useState } from 'react';
import {
    ConfirmDialog,
    fBytes,
    stateKey,
    useOwner,
} from '@/components/flow/flow-ui';
import type { HostStats, Runner } from '@/components/flow/types';
import { num } from '@/components/flow/types';
import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { cn } from '@/lib/utils';
import flow from '@/lib/routes';

export const KINDS: Record<
    string,
    { label: string; icon: ComponentType<{ className?: string }> }
> = {
    RUNNER_KIND_MACHINE: { label: 'Machine', icon: Server },
    RUNNER_KIND_STREAM: { label: 'App on the work stream', icon: Radio },
    RUNNER_KIND_HTTPS: { label: 'HTTPS site', icon: Globe },
};

export const kindOf = (r: Runner) =>
    KINDS[r.kind ?? ''] ?? { label: 'Runner', icon: Cpu };

/** Online with nothing to do */
export const isIdle = (r: Runner): boolean =>
    stateKey(r.state) === 'ONLINE' && (r.currentJobs?.length ?? 0) === 0;

function Bar({
    label,
    value,
    text,
}: {
    label: string;
    value: number;
    text: string;
}) {
    const pct = Math.max(0, Math.min(100, value));

    return (
        <div className="flex items-center gap-2 text-xs">
            <span className="w-10 shrink-0 text-muted-foreground">{label}</span>
            <div className="h-1.5 flex-1 overflow-hidden rounded-full bg-muted">
                <div
                    className={cn(
                        'h-full rounded-full',
                        pct > 85
                            ? 'bg-red-600'
                            : pct > 65
                              ? 'bg-amber-500'
                              : 'bg-green-600',
                    )}
                    style={{ width: `${pct}%` }}
                />
            </div>
            <span className="w-24 shrink-0 text-right tabular-nums">
                {text}
            </span>
        </div>
    );
}

/** The host's CPU, memory and load (HostStats) */
export function HostBars({ stats }: { stats?: HostStats }) {
    if (
        !stats ||
        (num(stats.memTotal) === 0 && !stats.cpuPct && !stats.load?.length)
    ) {
        return (
            <p className="text-xs text-muted-foreground">
                No host numbers yet.
            </p>
        );
    }

    const mem =
        num(stats.memTotal) > 0
            ? (num(stats.memUsed) / num(stats.memTotal)) * 100
            : 0;
    const load = stats.load ?? [];
    const cpus = stats.cpus || 1;

    return (
        <div className="flex flex-col gap-1.5" data-test="host-stats">
            <Bar
                label="CPU"
                value={stats.cpuPct ?? 0}
                text={`${(stats.cpuPct ?? 0).toFixed(0)}%`}
            />
            <Bar
                label="Memory"
                value={mem}
                text={`${fBytes(num(stats.memUsed))} / ${fBytes(num(stats.memTotal))}`}
            />
            {load.length > 0 && (
                <Bar
                    label="Load"
                    value={((load[0] ?? 0) / cpus) * 100}
                    text={load.map((l) => l.toFixed(2)).join(' ')}
                />
            )}
        </div>
    );
}

type Action =
    | 'approve'
    | 'reject'
    | 'pause'
    | 'drain'
    | 'resume'
    | 'rotate_token'
    | 'remove';

/**
 * What the owner may do to a runner: approve or reject a waiting one, pause, drain, resume, rotate its token (shown
 * once) and remove it (confirmed). `compact` is one menu (a card); otherwise buttons (the runner's page).
 */
export function RunnerActions({
    runner,
    compact = false,
}: {
    runner: Runner;
    compact?: boolean;
}) {
    const owner = useOwner();
    const key = stateKey(runner.state);
    const [ask, setAsk] = useState<'rotate_token' | 'remove' | null>(null);
    const send = (action: Action) =>
        router.post(
            flow.runners.action.url({ id: runner.id }),
            { action },
            { preserveScroll: true, preserveState: true },
        );

    const items: {
        action: Action;
        label: string;
        icon: ComponentType<{ className?: string }>;
        show: boolean;
        confirm?: boolean;
    }[] = [
        {
            action: 'approve',
            label: 'Approve',
            icon: Check,
            show: key === 'PENDING',
        },
        {
            action: 'reject',
            label: 'Reject',
            icon: UserX,
            show: key === 'PENDING',
        },
        {
            action: 'pause',
            label: 'Pause',
            icon: Pause,
            show: ['ONLINE', 'BUSY'].includes(key),
        },
        {
            action: 'drain',
            label: 'Drain',
            icon: Waves,
            show: ['ONLINE', 'BUSY'].includes(key),
        },
        {
            action: 'resume',
            label: 'Resume',
            icon: Play,
            show: ['PAUSED', 'DRAINING'].includes(key),
        },
        {
            action: 'rotate_token',
            label: 'Rotate token',
            icon: KeyRound,
            show: key !== 'PENDING' && key !== 'REJECTED',
            confirm: true,
        },
        {
            action: 'remove',
            label: 'Remove',
            icon: Trash2,
            show: true,
            confirm: true,
        },
    ];
    const shown = items.filter((i) => i.show);
    const run = (i: (typeof items)[number]) =>
        i.confirm
            ? setAsk(i.action as 'rotate_token' | 'remove')
            : send(i.action);

    return (
        <>
            {compact ? (
                <DropdownMenu>
                    <DropdownMenuTrigger asChild>
                        <Button
                            size="sm"
                            variant="outline"
                            aria-label={`Actions for ${runner.name}`}
                            title={owner ? undefined : OWNER_ONLY_REASON}
                            disabled={!owner}
                        >
                            <EllipsisVertical className="size-4" /> Actions
                        </Button>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent align="end">
                        {shown.map((i, n) => (
                            <span key={i.action}>
                                {i.action === 'remove' && n > 0 && (
                                    <DropdownMenuSeparator />
                                )}
                                <DropdownMenuItem
                                    onSelect={() => run(i)}
                                    variant={
                                        i.action === 'remove'
                                            ? 'destructive'
                                            : undefined
                                    }
                                >
                                    <i.icon className="size-4" /> {i.label}
                                </DropdownMenuItem>
                            </span>
                        ))}
                    </DropdownMenuContent>
                </DropdownMenu>
            ) : (
                <div className="flex flex-wrap gap-2">
                    {shown.map((i) => (
                        <Button
                            key={i.action}
                            size="sm"
                            variant="outline"
                            disabled={!owner}
                            title={owner ? undefined : OWNER_ONLY_REASON}
                            onClick={() => run(i)}
                        >
                            <i.icon className="size-4" /> {i.label}
                        </Button>
                    ))}
                </div>
            )}
            <ConfirmDialog
                open={ask === 'rotate_token'}
                onOpenChange={(o) => !o && setAsk(null)}
                destructive={false}
                title={`Rotate the token of ${runner.name}?`}
                confirm="Rotate the token"
                icon={<KeyRound className="size-4" />}
                onConfirm={() => send('rotate_token')}
            >
                The runner stops being able to work until its new token is set
                on it. The new token is shown once.
            </ConfirmDialog>
            <ConfirmDialog
                open={ask === 'remove'}
                onOpenChange={(o) => !o && setAsk(null)}
                title={`Remove ${runner.name}?`}
                confirm="Remove the runner"
                icon={<Trash2 className="size-4" />}
                onConfirm={() => send('remove')}
            >
                Flow forgets this runner and its token. Jobs it holds go back to
                the queue. This can’t be undone.
            </ConfirmDialog>
        </>
    );
}
