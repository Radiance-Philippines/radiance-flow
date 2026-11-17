/*
 * The pieces every Flow page shares: the shell (heading, tabs, owner note, session expiry), the states of data that
 * comes from Flow (loading with a "slow" note, offline, error), state badges, the one-time secret dialog, a confirm
 * dialog, and useFlowLive (polling today; Flow's WebSocket later behind the same call).
 */
import {
    AlertTriangle,
    Check,
    Loader2,
    Lock,
    Radio,
    RefreshCw,
    ShieldAlert,
    WifiOff,
    X,
} from 'lucide-react';
import type { ReactNode } from 'react';
import { useEffect, useRef, useState, useSyncExternalStore } from 'react';
import { FlowNav } from '@/components/flow/flow-nav';
import type { Answer, FlowError, SecretOnce } from '@/components/flow/types';
import { isError, num } from '@/components/flow/types';
import Heading from '@/components/heading';
import { OwnerOnlyNote } from '@/components/owner-only-note';
import {
    Callout,
    CopyLine,
} from '@/components/network-ui';
import { ago, when } from '@/components/radiance';
import { Button } from '@/components/ui/button';
import {
    Dialog,
    DialogContent,
    DialogDescription,
    DialogFooter,
    DialogHeader,
    DialogTitle,
} from '@/components/ui/dialog';
import { Skeleton } from '@/components/ui/skeleton';
import { readJson } from '@/lib/actions';
import { useConnection } from '@/lib/connection';
import { liveHub, onWatchers, registerWatcher, watcherCount } from '@/lib/live';
import { onSecret, router } from '@/lib/router';
import { useIsOwner } from '@/lib/page-data';
import { cn } from '@/lib/utils';

/* ------------------------------------------------------------------------------------------------ the shell */

export function FlowShell({
    title,
    description,
    actions,
    ownerWhat,
    secretDialog = true,
    waiting = false,
    children,
}: {
    title: string;
    description: string;
    actions?: ReactNode;
    /** For staff who are not the owner: "change pipelines" → "Only the owner can change pipelines" */
    ownerWhat?: string;
    secretDialog?: boolean;
    /** The page's data hasn't come yet (a table shows its own skeleton): say so when Flow is slow */
    waiting?: boolean;
    children: ReactNode;
}) {
    useEffect(() => {
        document.title = `Flow · ${title}`;
    }, [title]);

    return (
        <>
            <div className="flex w-full flex-col gap-5 p-4 md:p-6">
                <div className="flex flex-wrap items-start justify-between gap-3">
                    <Heading title={title} description={description} />
                    <div className="flex flex-wrap items-center gap-2">
                        <LiveBadge />
                        {actions}
                    </div>
                </div>
                <FlowNav />
                {ownerWhat && <OwnerOnlyNote what={ownerWhat} />}
                {children}
                {waiting && <SlowNote />}
            </div>
            {secretDialog && <SecretDialog />}
        </>
    );
}

/* ------------------------------------------------------------------------------------- data from Flow */

/** After a few seconds of waiting: Flow is slow */
export function SlowNote() {
    const [slow, setSlow] = useState(false);

    useEffect(() => {
        const t = setTimeout(() => setSlow(true), 3000);

        return () => clearTimeout(t);
    }, []);

    return slow ? (
        <p
            role="status"
            className="flex items-center gap-2 text-sm text-muted-foreground"
            data-test="flow-slow"
        >
            <Loader2 className="size-4 animate-spin" />
            Flow is slow to answer. Still waiting…
        </p>
    ) : null;
}

/** Loading: the page's own skeleton, and after a few seconds a note that Flow is slow */
export function Loading({ children }: { children?: ReactNode }) {
    return (
        <div
            className="flex flex-col gap-3"
            aria-busy="true"
            aria-label="Loading"
        >
            {children ?? <CardSkeleton />}
            <SlowNote />
        </div>
    );
}

export function CardSkeleton({ rows = 4 }: { rows?: number }) {
    return (
        <div className="flex flex-col gap-3 rounded-xl border bg-card p-4">
            <Skeleton className="h-5 w-1/3" />
            {Array.from({ length: rows }, (_, i) => (
                <Skeleton
                    key={i}
                    className="h-4"
                    style={{ width: `${92 - i * 11}%` }}
                />
            ))}
        </div>
    );
}

export function TilesSkeleton({ tiles = 6 }: { tiles?: number }) {
    return (
        <div className="grid grid-cols-2 gap-3 md:grid-cols-3 xl:grid-cols-6">
            {Array.from({ length: tiles }, (_, i) => (
                <div
                    key={i}
                    className="flex flex-col gap-2 rounded-xl border bg-card p-4"
                >
                    <Skeleton className="h-3 w-1/2" />
                    <Skeleton className="h-7 w-2/3" />
                </div>
            ))}
        </div>
    );
}

/** Flow can't be reached (offline) or refused the read (error), with a way to try again */
export function Unavailable({ answer }: { answer: FlowError }) {
    const [busy, setBusy] = useState(false);
    const c = useConnection();

    // the session ended: the notice at the top says so, nothing else to show here
    if (answer.ended) {
        return null;
    }

    // Flow dropped after something was shown: the notice on top has the Try again; this page has nothing yet
    if (answer.offline && c.down && c.lastOk !== null) {
        return (
            <p className="text-sm text-muted-foreground" data-test="flow-offline">
                Nothing to show here yet: Flow isn’t answering. This fills in when it does.
            </p>
        );
    }

    if (answer.denied) {
        return (
            <Callout tone="info" icon={Lock} title="You can’t see this">
                <p data-test="flow-denied">
                    Your account doesn’t have access to this part of Flow. Ask
                    the owner.
                </p>
            </Callout>
        );
    }

    return (
        <Callout
            tone={answer.offline ? 'warn' : 'error'}
            icon={answer.offline ? WifiOff : AlertTriangle}
            title={answer.offline ? 'Flow is unreachable' : 'Flow couldn’t load this'}
            className="data-[offline=true]:border-dashed"
        >
            <p data-test={answer.offline ? 'flow-offline' : 'flow-error'}>
                {answer.offline
                    ? 'Your browser can’t reach Flow right now, so there is nothing to show. Jobs already in Flow keep running; try again in a moment.'
                    : 'Flow ran into a problem and could not load this. Try again in a moment; if it keeps happening, tell Radiance.'}
            </p>
            {!answer.offline && answer.error !== '' && (
                <details className="text-xs" data-test="flow-error-details">
                    <summary className="cursor-pointer">Technical details</summary>
                    <p className="mt-1 [overflow-wrap:anywhere]">{answer.error}</p>
                </details>
            )}
            <Button
                size="sm"
                variant="outline"
                className="mt-2 self-start"
                disabled={busy}
                onClick={() =>
                    router.reload({
                        onStart: () => setBusy(true),
                        onFinish: () => setBusy(false),
                    })
                }
            >
                <RefreshCw className={cn('size-4', busy && 'animate-spin')} />{' '}
                Try again
            </Button>
        </Callout>
    );
}

/** loading → skeleton, failed → offline / error, else the children with the data */
export function Boundary<T>({
    data,
    skeleton,
    children,
}: {
    data: Answer<T>;
    skeleton?: ReactNode;
    children: (data: T) => ReactNode;
}) {
    if (data === undefined || data === null) {
        return <Loading>{skeleton}</Loading>;
    }

    if (isError(data)) {
        return <Unavailable answer={data} />;
    }

    return <>{children(data as T)}</>;
}

/* ---------------------------------------------------------------------------------------------- badges */

const TONES = {
    ok: 'border-green-600/40 bg-green-600/10 text-green-800 dark:text-green-300',
    busy: 'border-sky-500/40 bg-sky-500/10 text-sky-800 dark:text-sky-300',
    warn: 'border-amber-500/40 bg-amber-500/10 text-amber-900 dark:text-amber-300',
    bad: 'border-red-600/40 bg-red-600/10 text-red-800 dark:text-red-300',
    idle: 'border-border bg-muted text-muted-foreground',
} as const;

const DOTS = {
    ok: 'bg-green-600',
    busy: 'bg-sky-500 animate-pulse',
    warn: 'bg-amber-500',
    bad: 'bg-red-600',
    idle: 'bg-muted-foreground/60',
} as const;

const STATE_TONE: Record<string, keyof typeof TONES> = {
    PENDING: 'idle',
    QUEUED: 'idle',
    WAITING: 'idle',
    RUNNING: 'busy',
    BUSY: 'busy',
    RETRYING: 'warn',
    WAITING_APPROVAL: 'warn',
    PAUSED: 'warn',
    DRAINING: 'warn',
    COMPLETED: 'ok',
    SUCCEEDED: 'ok',
    ONLINE: 'ok',
    FAILED: 'bad',
    LOST: 'bad',
    TIMED_OUT: 'bad',
    REJECTED: 'bad',
    OFFLINE: 'idle',
    CANCELLED: 'idle',
    SKIPPED: 'idle',
};

/** "JOB_STATE_WAITING_APPROVAL" → "WAITING_APPROVAL" */
export const stateKey = (state?: string): string =>
    (state ?? '').replace(/^[A-Z]+_STATE_/, '');

const words = (s: string): string =>
    s.charAt(0).toUpperCase() + s.slice(1).toLowerCase().replaceAll('_', ' ');

/** A state with its colour dot. `runner`: a pending runner waits for approval, an online one with no job is idle. */
export function StateBadge({
    state,
    runner,
    idle,
}: {
    state?: string;
    runner?: boolean;
    idle?: boolean;
}) {
    const key = stateKey(state) || 'PENDING';
    const label =
        runner && key === 'PENDING'
            ? 'Waiting for approval'
            : runner && key === 'ONLINE' && idle
              ? 'Idle'
              : words(key);
    const tone =
        runner && key === 'PENDING' ? 'warn' : (STATE_TONE[key] ?? 'idle');

    return (
        <span
            className={cn(
                'inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-xs font-medium whitespace-nowrap',
                TONES[tone],
            )}
            data-state={key.toLowerCase()}
        >
            <span className={cn('size-2 rounded-full', DOTS[tone])} />
            {label}
        </span>
    );
}

/* ---------------------------------------------------------------------------------------------- numbers */

export const fAgo = (ms?: string | number): string =>
    num(ms) > 0 ? ago(num(ms) / 1000) : '—';

export const fWhen = (ms?: string | number): string =>
    num(ms) > 0 ? when(num(ms) / 1000) : '—';

export function fDuration(ms: number): string {
    if (ms < 1000) {
        return `${Math.round(ms)} ms`;
    }

    const s = ms / 1000;

    if (s < 90) {
        return `${s.toFixed(s < 10 ? 1 : 0)} s`;
    }

    if (s < 5400) {
        return `${Math.round(s / 60)} min`;
    }

    return `${(s / 3600).toFixed(1)} h`;
}

export const fCount = (n: number): string => n.toLocaleString('en-US');

export function fBytes(n: number): string {
    const units = ['B', 'KB', 'MB', 'GB'];
    let i = 0;

    while (n >= 1024 && i < units.length - 1) {
        n /= 1024;
        i++;
    }

    return `${i < 2 ? n.toFixed(0) : n.toFixed(1)} ${units[i]}`;
}

/* ------------------------------------------------------------------------------------------ secrets once */

/**
 * What came back once (a hook's secret, a registration code, a rotated token). It is kept here until the
 * person closes it; reloading the page loses it, which is the point: Flow keeps only a hash.
 */
export function useFlashSecret(): [SecretOnce | null, () => void] {
    const [secret, setSecret] = useState<SecretOnce | null>(null);

    useEffect(() => onSecret(setSecret), []);

    return [secret, () => setSecret(null)];
}

export function SecretFields({ secret }: { secret: SecretOnce }) {
    return (
        <div className="flex flex-col gap-3" data-test="flow-secret">
            <Callout tone="warn" icon={ShieldAlert} title="Shown only once">
                <p>
                    Flow keeps just a hash of it. Copy it now and keep it
                    somewhere safe; if you lose it, make a new one.
                </p>
            </Callout>
            {secret.fields.map((f) => (
                <CopyLine key={f.label} label={f.label} text={f.value} />
            ))}
        </div>
    );
}

export function SecretDialog() {
    const [secret, clear] = useFlashSecret();

    return (
        <Dialog
            open={secret !== null}
            onOpenChange={(open) => !open && clear()}
        >
            <DialogContent className="sm:max-w-lg">
                <DialogHeader>
                    <DialogTitle>{secret?.title}</DialogTitle>
                    <DialogDescription>
                        Copy{' '}
                        {secret && secret.fields.length > 1 ? 'these' : 'this'}{' '}
                        before you close the window.
                    </DialogDescription>
                </DialogHeader>
                {secret && <SecretFields secret={secret} />}
                <DialogFooter>
                    <Button onClick={clear}>
                        <Check className="size-4" /> I have copied it
                    </Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}

/* ---------------------------------------------------------------------------------------------- confirm */

/** "Are you sure" for a change that can't be undone */
export function ConfirmDialog({
    open,
    onOpenChange,
    title,
    children,
    confirm,
    icon,
    destructive = true,
    onConfirm,
}: {
    open: boolean;
    onOpenChange: (open: boolean) => void;
    title: string;
    children: ReactNode;
    confirm: string;
    icon: ReactNode;
    destructive?: boolean;
    onConfirm: () => void;
}) {
    return (
        <Dialog open={open} onOpenChange={onOpenChange}>
            <DialogContent>
                <DialogHeader>
                    <DialogTitle>{title}</DialogTitle>
                    <DialogDescription asChild>
                        <div>{children}</div>
                    </DialogDescription>
                </DialogHeader>
                <DialogFooter>
                    <Button
                        variant="outline"
                        onClick={() => onOpenChange(false)}
                    >
                        <X className="size-4" /> Cancel
                    </Button>
                    <Button
                        variant={destructive ? 'destructive' : 'default'}
                        onClick={() => {
                            onOpenChange(false);
                            onConfirm();
                        }}
                    >
                        {icon} {confirm}
                    </Button>
                </DialogFooter>
            </DialogContent>
        </Dialog>
    );
}

/* ---------------------------------------------------------------------------------------------- live */

/**
 * The live view of a page: Flow's WebSocket (`topics`: flow.jobs, flow.runners, flow.runs, flow.alerts,
 * flow.logs:<job id>) says something changed and the page reads its visible data again. While the socket is down the
 * page polls every `every` ms (5 s) instead.
 */
export function useFlowLive(
    topics: string[],
    {
        every = 5000,
        enabled = true,
    }: { only?: string[]; every?: number; enabled?: boolean },
): void {
    const key = topics.join(',');
    const [socket, setSocket] = useState(liveHub().state());

    useEffect(() => liveHub().onState(setSocket), []);

    useEffect(() => {
        if (!enabled) {
            return;
        }

        let timer: ReturnType<typeof setTimeout> | null = null;
        const refetch = () => {
            if (timer === null) {
                // a burst of events is one read
                timer = setTimeout(() => {
                    timer = null;
                    void router.reload();
                }, 250);
            }
        };
        const stop = liveHub().watch(key.split(','), refetch);
        const unregister = registerWatcher();

        return () => {
            stop();
            unregister();
            if (timer !== null) clearTimeout(timer);
        };
    }, [key, enabled]);

    useEffect(() => {
        if (!enabled || socket === 'ws') {
            return;
        }

        const t = setInterval(() => void router.reload(), every);

        return () => clearInterval(t);
    }, [enabled, socket, every]);
}

/** Whether this page is live: "Live" while the socket is up, else how often it polls. Only shown when a view watches. */
export function LiveBadge({ every = 5 }: { every?: number }) {
    const [socket, setSocket] = useState(liveHub().state());
    const watching = useSyncExternalStore(onWatchers, () => watcherCount() > 0);

    useEffect(() => liveHub().onState(setSocket), []);

    if (!watching) {
        return null;
    }

    const live = socket === 'ws';

    return (
        <span
            role="status"
            data-test="live-badge"
            data-live={live}
            className="inline-flex items-center gap-1.5 rounded-full border bg-card px-2.5 py-1 text-xs text-muted-foreground"
        >
            {live ? <Radio className="size-3.5" /> : <RefreshCw className="size-3.5" />}
            <span
                className={cn('size-1.5 rounded-full', live ? 'bg-green-500' : 'bg-amber-500')}
                aria-hidden
            />
            {live ? 'Live' : `Polling every ${every} s`}
        </span>
    );
}

/** the owner flag: only the owner changes things */
export const useOwner = useIsOwner;

export const flowJson = readJson;
