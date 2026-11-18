/*
 * One alert in full (a sheet, like the job's): what it is, when it opened and closed and who closed it, a link to what
 * it is about, and Close / Reopen for the owner (staff don't see them). It reads the alert by id from Flow itself and
 * again whenever the page reads again (Flow's `flow.alerts` events make the page do that), so what it shows is current.
 */
import {
    ArrowUpRight,
    Link2Off,
    Lock,
    RotateCcw,
    X,
} from 'lucide-react';
import { useCallback, useEffect, useState } from 'react';
import { Link } from '@/components/link';
import { fAgo, fWhen, useOwner } from '@/components/flow/flow-ui';
import type { Alert } from '@/components/flow/types';
import { Button } from '@/components/ui/button';
import {
    Sheet,
    SheetContent,
    SheetDescription,
    SheetHeader,
    SheetTitle,
} from '@/components/ui/sheet';
import { Skeleton } from '@/components/ui/skeleton';
import { Callout } from '@/components/network-ui';
import { OWNER_ONLY_REASON } from '@/hooks/use-is-owner';
import { api, plain } from '@/lib/api';
import { kindOf, plainMessage, resolveTarget, type Target } from '@/lib/alerts';
import { onReload, router } from '@/lib/router';
import flow from '@/lib/routes';
import { cn } from '@/lib/utils';

/** Open or Closed, as a soft pill */
export function AlertStatus({ alert }: { alert: Alert }) {
    return (
        <span
            className={cn(
                'inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-xs font-medium whitespace-nowrap',
                alert.open
                    ? 'border-amber-500/40 bg-amber-500/10 text-amber-900 dark:text-amber-300'
                    : 'border-border bg-muted text-muted-foreground',
            )}
            data-test="alert-status"
        >
            <span className={cn('size-2 rounded-full', alert.open ? 'bg-amber-500' : 'bg-muted-foreground/60')} />
            {alert.open ? 'Open' : 'Closed'}
        </span>
    );
}

/** The kind with its icon */
export function AlertKind({ kind, className }: { kind?: string; className?: string }) {
    const k = kindOf(kind);

    return (
        <span className={cn('inline-flex items-center gap-1.5 font-medium', className)}>
            <k.icon className="size-4 shrink-0 text-amber-600" /> {k.label}
        </span>
    );
}

/** Close (open alert) or Reopen (closed alert): owner only; staff see the button switched off, with the reason */
export function AlertActions({
    alert,
    size = 'sm',
    onDone,
}: {
    alert: Alert;
    size?: 'sm' | 'default';
    onDone?: () => void;
}) {
    const owner = useOwner();
    const [busy, setBusy] = useState(false);

    const reason = owner ? undefined : OWNER_ONLY_REASON;

    const run = (url: string) =>
        router.post(url, {}, { preserveScroll: true, only: ['data'], onStart: () => setBusy(true), onFinish: () => setBusy(false), onSuccess: onDone });

    return alert.open ? (
        <Button
            size={size}
            variant="outline"
            disabled={!owner || busy}
            title={reason}
            data-test="alert-close"
            onClick={(e) => {
                e.stopPropagation();
                void run(flow.alerts.close.url({ id: alert.id }));
            }}
        >
            <X className="size-4" /> Close
        </Button>
    ) : (
        <Button
            size={size}
            variant="outline"
            disabled={!owner || busy}
            title={reason}
            data-test="alert-reopen"
            onClick={(e) => {
                e.stopPropagation();
                void run(flow.alerts.reopen.url({ id: alert.id }));
            }}
        >
            <RotateCcw className="size-4" /> Reopen
        </Button>
    );
}

type Read = { alert: Alert | null; failure: string | null; gone: boolean };

/** The alert by id, read again whenever the page reads again */
export function useAlert(id: string | null, known: Alert | null): Read {
    const [alert, setAlert] = useState<Alert | null>(known);
    const [failure, setFailure] = useState<string | null>(null);
    const [gone, setGone] = useState(false);
    const [tick, setTick] = useState(0);

    useEffect(() => onReload(() => setTick((t) => t + 1)), []);

    useEffect(() => {
        setAlert((old) => (old?.id === id ? old : known?.id === id ? known : null));
        setGone(false);
        // eslint-disable-next-line react-hooks/exhaustive-deps
    }, [id]);

    const load = useCallback(async () => {
        if (!id) {
            return;
        }

        try {
            const r = await api<{ alerts?: Alert[] }>('Monitor/Alerts', { id });
            const found = r.alerts?.[0] ?? null;

            setAlert(found);
            setGone(found === null);
            setFailure(null);
        } catch (e) {
            setFailure(plain(e));
        }
    }, [id]);

    useEffect(() => {
        void load();
    }, [load, tick]);

    return { alert, failure, gone };
}

function Row({ label, children }: { label: string; children: React.ReactNode }) {
    return (
        <div className="grid grid-cols-[7rem_1fr] gap-x-3 gap-y-1 text-sm">
            <dt className="text-muted-foreground">{label}</dt>
            <dd className="min-w-0 [overflow-wrap:anywhere]">{children}</dd>
        </div>
    );
}

/** Where the alert points: a link, or its subject as plain text when it can't be resolved */
function About({ alert }: { alert: Alert }) {
    const [target, setTarget] = useState<Target | null | undefined>(undefined);

    useEffect(() => {
        let live = true;

        setTarget(undefined);
        void resolveTarget(alert).then((t) => live && setTarget(t));

        return () => {
            live = false;
        };
    }, [alert.id, alert.kind, alert.subject, alert.message]); // eslint-disable-line react-hooks/exhaustive-deps

    if (target === undefined) {
        return <Skeleton className="h-9 w-48" />;
    }

    if (target === null) {
        return (
            <p className="flex items-start gap-2 text-sm text-muted-foreground" data-test="alert-about-plain">
                <Link2Off className="mt-0.5 size-4 shrink-0" />
                <span className="[overflow-wrap:anywhere]">
                    {alert.subject || 'Nothing named'}: this no longer points at anything Flow has, so there is no page to open.
                </span>
            </p>
        );
    }

    return (
        <Button variant="outline" className="h-auto min-h-9 w-fit max-w-full justify-start whitespace-normal text-left" asChild>
            <Link href={target.href} data-test="alert-about">
                <ArrowUpRight className="size-4 shrink-0" /> {target.label}
            </Link>
        </Button>
    );
}

export function AlertBody({ alert }: { alert: Alert }) {
    const owner = useOwner();
    const by = alert.closedBy ?? '';

    return (
        <div className="flex flex-col gap-5" data-test="alert-detail">
            <div className="flex flex-wrap items-center gap-2">
                <AlertStatus alert={alert} />
            </div>
            <dl className="flex flex-col gap-2">
                <Row label="Kind">
                    <AlertKind kind={alert.kind} />
                </Row>
                <Row label="Subject">{alert.subject || '—'}</Row>
                <Row label="Opened">
                    {fWhen(alert.at)} <span className="text-muted-foreground">· {fAgo(alert.at)}</span>
                </Row>
                <Row label="Closed">
                    {alert.open ? (
                        <span className="text-muted-foreground">Still open</span>
                    ) : (
                        <>
                            {fWhen(alert.closedAt)} <span className="text-muted-foreground">· {fAgo(alert.closedAt)}</span>
                        </>
                    )}
                </Row>
                <Row label="Closed by">
                    {alert.open ? (
                        <span className="text-muted-foreground">—</span>
                    ) : by === 'flow' ? (
                        'Flow, when the cause went away'
                    ) : by !== '' ? (
                        by
                    ) : (
                        <span className="text-muted-foreground">Not recorded</span>
                    )}
                </Row>
            </dl>
            <div className="flex flex-col gap-1.5">
                <h3 className="text-sm font-medium">What happened</h3>
                <p className="rounded-lg border bg-muted/40 p-3 text-sm whitespace-pre-wrap [overflow-wrap:anywhere]" data-test="alert-message">
                    {plainMessage(alert.message) || '—'}
                </p>
            </div>
            <div className="flex flex-col gap-1.5">
                <h3 className="text-sm font-medium">What it is about</h3>
                <About alert={alert} />
            </div>
            <div className="flex flex-wrap items-center gap-3 border-t pt-4">
                <AlertActions alert={alert} size="default" />
                {!owner && (
                    <p className="flex items-center gap-2 text-sm text-muted-foreground" data-test="alert-owner-only">
                        <Lock className="size-4 shrink-0" /> Only the owner can close or reopen alerts.
                    </p>
                )}
            </div>
        </div>
    );
}

/** The sheet: open while `id` is set. `known` is the row it was opened from (shown at once, then read fresh). */
export function AlertSheet({
    id,
    known,
    onClose,
}: {
    id: string | null;
    known: Alert | null;
    onClose: () => void;
}) {
    const { alert, failure, gone } = useAlert(id, known);

    return (
        <Sheet open={id !== null} onOpenChange={(o) => !o && onClose()}>
            <SheetContent className="scroll-thin w-full overflow-y-auto sm:max-w-xl">
                <SheetHeader>
                    <SheetTitle className="flex items-center gap-2">{alert ? <AlertKind kind={alert.kind} /> : 'Alert'}</SheetTitle>
                    <SheetDescription>
                        Alert details, kept current while this is open.
                    </SheetDescription>
                </SheetHeader>
                <div className="px-4 pb-6">
                    {alert ? (
                        <AlertBody alert={alert} />
                    ) : gone ? (
                        <Callout tone="info" title="This alert is gone">
                            <p>Flow no longer has it (closed alerts are cleared after a while).</p>
                        </Callout>
                    ) : failure ? (
                        <Callout tone="warn" title="Flow didn’t answer">
                            <p>{failure}</p>
                        </Callout>
                    ) : (
                        <div className="flex flex-col gap-3" aria-busy="true" aria-label="Loading">
                            <Skeleton className="h-5 w-1/2" />
                            <Skeleton className="h-4 w-full" />
                            <Skeleton className="h-4 w-3/4" />
                        </div>
                    )}
                    {alert && failure && (
                        <Callout tone="warn" title="Flow didn’t answer" className="mt-3">
                            <p>Showing what it last said. {failure}</p>
                        </Callout>
                    )}
                </div>
            </SheetContent>
        </Sheet>
    );
}
