/** Small shared states and form bits (Callout, EmptyState, Field, StepRail, CopyLine), from the admin's Network page. */
import { Check, Copy, Info, Lock, LogIn } from 'lucide-react';
import type { ComponentType, ReactNode } from 'react';
import { useEffect, useState } from 'react';
import { Button } from '@/components/ui/button';
import { onSessionEnded, signInUrl } from '@/lib/session';
import { cn } from '@/lib/utils';


const TONE = {
    info: 'border-sky-500/40 bg-sky-500/10 text-sky-900 dark:text-sky-200',
    warn: 'border-amber-500/40 bg-amber-500/10 text-amber-900 dark:text-amber-200',
    error: 'border-red-600/40 bg-red-600/10 text-red-800 dark:text-red-300',
    ok: 'border-green-600/40 bg-green-600/10 text-green-900 dark:text-green-300',
};

export function Callout({
    tone = 'info',
    icon: Icon = Info,
    title,
    children,
    className,
}: {
    tone?: keyof typeof TONE;
    icon?: ComponentType<{ className?: string }>;
    title: ReactNode;
    children?: ReactNode;
    className?: string;
}) {
    return (
        <div
            role={tone === 'error' ? 'alert' : undefined}
            className={cn(
                'flex gap-3 rounded-lg border p-3 text-sm',
                TONE[tone],
                className,
            )}
        >
            <Icon className="mt-0.5 size-4 shrink-0" />
            <div className="flex min-w-0 flex-1 flex-col gap-1">
                <p className="font-semibold">{title}</p>
                {children}
            </div>
        </div>
    );
}


/** Nothing here yet: what this is for, and the first thing to do */
export function EmptyState({
    icon: Icon,
    title,
    children,
    action,
    className,
}: {
    icon: ComponentType<{ className?: string }>;
    title: string;
    children?: ReactNode;
    action?: ReactNode;
    className?: string;
}) {
    return (
        <div
            className={cn(
                'flex flex-col items-start gap-2 rounded-lg border border-dashed bg-card p-5 text-sm',
                className,
            )}
        >
            <span className="grid size-10 place-items-center rounded-full bg-[#f38a35]/15 text-[#f38a35]">
                <Icon className="size-5" />
            </span>
            <p className="text-base font-semibold">{title}</p>
            {children && (
                <div className="text-muted-foreground">{children}</div>
            )}
            {action}
        </div>
    );
}

/** One field's error, under it */
export function FieldError({ error }: { error?: string }) {
    if (!error) return null;
    return (
        <p
            role="alert"
            className="text-xs font-medium text-red-600 dark:text-red-400"
        >
            {error}
        </p>
    );
}

export function CopyLine({ label, text }: { label: string; text: string }) {
    const [done, setDone] = useState(false);
    return (
        <div className="flex flex-col gap-1">
            <span className="text-xs font-medium text-muted-foreground">
                {label}
            </span>
            <div className="flex items-start gap-2">
                <code className="min-w-0 flex-1 rounded bg-muted px-2 py-1.5 font-mono text-xs break-all">
                    {text}
                </code>
                <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() =>
                        navigator.clipboard.writeText(text).then(() => {
                            setDone(true);
                            setTimeout(() => setDone(false), 2000);
                        })
                    }
                >
                    {done ? (
                        <Check className="size-4" />
                    ) : (
                        <Copy className="size-4" />
                    )}
                    {done ? 'Copied' : 'Copy'}
                </Button>
            </div>
        </div>
    );
}

/**
 * Secrets that came back (a join key, an OAuth client's, a webhook's) and haven't been seen: shown once, then

/** A labelled field with its hint and error */
export function Field({
    label,
    hint,
    error,
    htmlFor,
    children,
}: {
    label: string;
    hint?: ReactNode;
    error?: string;
    htmlFor?: string;
    children: ReactNode;
}) {
    return (
        <div className="flex flex-col gap-1.5">
            <label htmlFor={htmlFor} className="text-sm font-medium">
                {label}
            </label>
            {children}
            {hint && (
                <span className="text-xs text-muted-foreground">{hint}</span>
            )}
            <FieldError error={error} />
        </div>
    );
}


/** The steps of a longer form, one at a time (owner rule: never one long scroll) */
export function StepRail({
    steps,
    at,
    onPick,
}: {
    steps: string[];
    at: number;
    onPick: (i: number) => void;
}) {
    return (
        <ol
            className="flex flex-wrap gap-1.5"
            aria-label={`Step ${at + 1} of ${steps.length}`}
        >
            {steps.map((s, i) => (
                <li key={s}>
                    <button
                        type="button"
                        onClick={() => onPick(i)}
                        aria-current={i === at ? 'step' : undefined}
                        className={cn(
                            'inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-xs font-semibold',
                            i === at
                                ? 'border-[#f38a35] bg-[#f38a35] text-[#1b1d21]'
                                : i < at
                                  ? 'text-foreground'
                                  : 'text-muted-foreground',
                        )}
                    >
                        <span className="tabular-nums">{i + 1}</span> {s}
                    </button>
                </li>
            ))}
        </ol>
    );
}


/** A 401 while the app is open: the session ended (the session store tells us). */
export function useSessionGuard(): boolean {
    const [expired, setExpired] = useState(false);
    useEffect(() => onSessionEnded(() => setExpired(true)), []);
    return expired;
}

export function SessionExpired() {
    return (
        <Callout
            tone="warn"
            icon={Lock}
            title="Your session ended"
            className="fixed inset-x-3 top-3 z-50 mx-auto max-w-lg bg-amber-50 shadow-lg dark:bg-neutral-900"
        >
            <p>Your session ended, sign in again with Radiance ID.</p>
            <Button asChild size="sm" className="mt-2 self-start">
                <a href={signInUrl()}>
                    <LogIn className="size-4" /> Sign in with Radiance ID
                </a>
            </Button>
        </Callout>
    );
}
