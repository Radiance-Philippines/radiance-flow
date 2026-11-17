/*
 * The "Set up job" step: Flow opens every attempt's log with a `::group::Set up job` ... `::endgroup::` section of
 * `Key: value` lines (which runner, host, OS, labels, version, the queue, the attempt, how long the job waited).
 * It is shown as the first, collapsed step of the job, like GitHub Actions; the rest of the log follows.
 */
import { ChevronRight, ServerCog } from 'lucide-react';

const START = '::group::Set up job';
const END = '::endgroup::';

export type SetupInfo = {
    /** the lines in the order Flow wrote them */
    rows: [string, string][];
    runner: string;
};

/** Splits an attempt's log into its "Set up job" section (if it opens with one) and the rest */
export function splitSetup(text: string | null | undefined): {
    setup: SetupInfo | null;
    rest: string;
} {
    const log = text ?? '';

    if (!log.startsWith(START)) {
        return { setup: null, rest: log };
    }

    const end = log.indexOf(END);

    if (end < 0) {
        return { setup: null, rest: log };
    }

    const rows = log
        .slice(START.length, end)
        .split('\n')
        .map((l) => l.trim())
        .filter(Boolean)
        .map((l): [string, string] => {
            const i = l.indexOf(':');

            return i < 0
                ? [l, '']
                : [l.slice(0, i).trim(), l.slice(i + 1).trim()];
        });
    const runner = rows.find(([k]) => k === 'Runner')?.[1] ?? '';

    return {
        setup: { rows, runner },
        rest: log.slice(end + END.length).replace(/^\r?\n/, ''),
    };
}

/** A collapsed step (closed by default) listing what Flow knew when it leased the job */
export function SetupStep({ info }: { info: SetupInfo }) {
    const waited = info.rows.find(([k]) => k === 'Waited')?.[1];

    return (
        <details
            className="group rounded-lg border bg-muted/40 text-sm"
            data-test="setup-step"
        >
            <summary className="flex cursor-pointer list-none items-center gap-2 rounded-lg px-3 py-2 select-none [&::-webkit-details-marker]:hidden">
                <ChevronRight className="size-4 shrink-0 transition-transform group-open:rotate-90" />
                <ServerCog className="size-4 shrink-0" />
                <span className="font-medium">Set up job</span>
                <span className="min-w-0 truncate text-xs text-muted-foreground">
                    {info.runner && `on ${info.runner}`}
                    {waited && ` · waited ${waited}`}
                </span>
            </summary>
            <dl className="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 border-t px-3 py-2">
                {info.rows.map(([k, v]) => (
                    <div key={k} className="contents">
                        <dt className="text-muted-foreground">{k}</dt>
                        <dd className="min-w-0 font-mono text-xs break-words">
                            {v || '—'}
                        </dd>
                    </div>
                ))}
            </dl>
        </details>
    );
}
