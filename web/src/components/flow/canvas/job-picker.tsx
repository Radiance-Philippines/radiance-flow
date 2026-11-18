import { Check, ChevronsUpDown, RotateCcw, Search, TriangleAlert } from 'lucide-react';
import { useId, useMemo, useState } from 'react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Skeleton } from '@/components/ui/skeleton';
import type { RunnerJob, RunnerJobs } from '@/lib/runner-jobs';
import { cn } from '@/lib/utils';

type Source = RunnerJobs & { retry: () => void };

/** A job name is found by its name, a runner, a label or a queue */
const matches = (j: RunnerJob, q: string): boolean => {
    const needle = q.trim().toLowerCase();

    return (
        needle === '' ||
        [j.name, ...j.runners, ...j.labels, ...j.queues].some((t) =>
            t.toLowerCase().includes(needle),
        )
    );
};

/**
 * The Job field of a `job` step: type any name, or open the list of the job names the machine runners accept (name,
 * runners, labels) and pick one. A name no runner has yet is allowed, with a small warning.
 */
export function JobPicker({
    id,
    value,
    disabled,
    source,
    onType,
    onPick,
}: {
    id: string;
    value: string;
    disabled: boolean;
    source: Source;
    onType: (job: string) => void;
    onPick: (job: RunnerJob) => void;
}) {
    const [open, setOpen] = useState(false);
    const [query, setQuery] = useState('');
    const list = useId();
    const shown = useMemo(
        () => source.jobs.filter((j) => matches(j, query)),
        [source.jobs, query],
    );
    const unknown =
        value.trim() !== '' &&
        source.status === 'ready' &&
        !source.jobs.some((j) => j.name === value.trim());

    return (
        <div className="flex flex-col gap-1.5" data-test="job-picker">
            <div className="flex gap-1.5">
                <Input
                    id={id}
                    value={value}
                    disabled={disabled}
                    onChange={(e) => onType(e.target.value)}
                    placeholder="posv3.snapshot"
                    autoComplete="off"
                    spellCheck={false}
                    className="min-w-0 flex-1 font-mono text-sm"
                />
                <Popover
                    open={open}
                    onOpenChange={(o) => {
                        setOpen(o);
                        setQuery('');
                    }}
                >
                    <PopoverTrigger asChild>
                        <Button
                            type="button"
                            variant="outline"
                            disabled={disabled}
                            aria-label="Pick a job a runner takes"
                            aria-haspopup="listbox"
                            aria-expanded={open}
                            aria-controls={list}
                            data-test="job-pick"
                        >
                            <ChevronsUpDown className="size-4" /> Pick
                        </Button>
                    </PopoverTrigger>
                    <PopoverContent
                        align="end"
                        className="w-[min(24rem,calc(100vw-2rem))] rounded-xl p-2"
                        data-test="job-options"
                    >
                        <div className="relative">
                            <Search
                                className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground"
                                aria-hidden
                            />
                            <Input
                                autoFocus
                                value={query}
                                onChange={(e) => setQuery(e.target.value)}
                                placeholder="Search a job, runner or label"
                                aria-label="Search the jobs runners take"
                                className="h-9 pl-8"
                            />
                        </div>
                        <ul
                            id={list}
                            role="listbox"
                            aria-label="Jobs the runners take"
                            className="scroll-thin mt-2 flex max-h-72 flex-col gap-1 overflow-y-auto"
                        >
                            {source.status === 'loading' && (
                                <li aria-busy className="flex flex-col gap-1.5 p-1">
                                    <Skeleton className="h-10 w-full rounded-lg" />
                                    <Skeleton className="h-10 w-full rounded-lg" />
                                </li>
                            )}
                            {source.status === 'error' && (
                                <li className="flex flex-col items-start gap-2 p-2 text-sm text-muted-foreground">
                                    <span>The runners can’t be listed: {source.message}</span>
                                    <Button
                                        type="button"
                                        size="sm"
                                        variant="outline"
                                        onClick={source.retry}
                                    >
                                        <RotateCcw className="size-4" /> Try again
                                    </Button>
                                </li>
                            )}
                            {source.status === 'ready' && source.jobs.length === 0 && (
                                <li className="p-2 text-sm text-muted-foreground">
                                    No runner lists a job yet. Type the name in the field.
                                </li>
                            )}
                            {source.status === 'ready' &&
                                source.jobs.length > 0 &&
                                shown.length === 0 && (
                                    <li className="p-2 text-sm text-muted-foreground">
                                        No job matches “{query}”. You can still type it in the field.
                                    </li>
                                )}
                            {shown.map((j) => (
                                <li
                                    key={j.name}
                                    role="option"
                                    aria-selected={j.name === value}
                                >
                                    <button
                                        type="button"
                                        data-test={`job-option-${j.name}`}
                                        onClick={() => {
                                            onPick(j);
                                            setOpen(false);
                                        }}
                                        className={cn(
                                            'flex w-full items-start gap-2 rounded-lg px-2.5 py-2 text-left text-sm hover:bg-accent focus-visible:bg-accent focus-visible:outline-none',
                                            j.name === value && 'bg-accent',
                                        )}
                                    >
                                        <Check
                                            className={cn(
                                                'mt-0.5 size-4 shrink-0',
                                                j.name === value ? 'opacity-100' : 'opacity-0',
                                            )}
                                            aria-hidden
                                        />
                                        <span className="flex min-w-0 flex-col gap-0.5">
                                            <span className="truncate font-mono">{j.name}</span>
                                            <span className="truncate text-xs text-muted-foreground">
                                                {j.runners.join(', ')}
                                                {j.labels.length > 0 && ` · ${j.labels.join(', ')}`}
                                            </span>
                                        </span>
                                    </button>
                                </li>
                            ))}
                        </ul>
                    </PopoverContent>
                </Popover>
            </div>
            {unknown && (
                <p
                    className="flex items-center gap-1.5 text-xs text-amber-700 dark:text-amber-400"
                    data-test="job-unknown"
                >
                    <TriangleAlert className="size-3.5 shrink-0" /> No runner takes this job yet.
                </p>
            )}
            <span className="text-xs text-muted-foreground">
                The job name a runner takes, like posv3.snapshot.
            </span>
        </div>
    );
}
