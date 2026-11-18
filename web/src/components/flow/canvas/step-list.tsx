import { ChevronsDown, ChevronsUp, Hand, TriangleAlert } from 'lucide-react';
import { useState } from 'react';
import { Button } from '@/components/ui/button';
import { ICONS } from '@/components/flow/canvas/step-node';
import { StateBadge } from '@/components/flow/flow-ui';
import { cn } from '@/lib/utils';

export const STEP_LIST_PAGE = 20;

export type StepListItem = {
    id: string;
    icon: string;
    sub: string;
    needs: string[];
    approval?: boolean;
    errors?: number;
    state?: string;
    extra?: string;
};

/** The fallback under the canvas on a phone: the same steps as a list, a tap picks one */
export function StepList({
    items,
    selected,
    onPick,
    label = 'Steps',
    always = false,
}: {
    /** shown at every width (the run page's history); by default only on a phone, under the canvas */
    always?: boolean;
    items: StepListItem[];
    selected: string | null;
    onPick: (id: string) => void;
    label?: string;
}) {
    const [shown, setShown] = useState(STEP_LIST_PAGE);

    if (items.length === 0) {
        return null;
    }

    // the picked step stays in view even when it is past the page
    const at = items.findIndex((s) => s.id === selected);
    const count = Math.max(shown, at + 1);
    const hidden = items.length - count;

    return (
        <div className={cn('flex flex-col gap-1.5', !always && 'md:hidden')} data-test="step-list-wrap">
        <ul
            className="flex flex-col gap-1.5"
            aria-label={label}
            data-test="step-list"
        >
            {items.slice(0, count).map((s) => {
                const Icon = ICONS[s.icon] ?? ICONS.job;

                return (
                    <li key={s.id}>
                        <button
                            type="button"
                            onClick={() => onPick(s.id)}
                            aria-pressed={selected === s.id}
                            data-test={`list-${s.id}`}
                            className={cn(
                                'flex w-full flex-col gap-1 rounded-xl border bg-card p-3 text-left text-sm',
                                selected === s.id && 'ring-2 ring-[#f38a35]',
                                (s.errors ?? 0) > 0 && 'border-red-600',
                            )}
                        >
                            <span className="flex items-center gap-2">
                                <Icon className="size-4 shrink-0 text-muted-foreground" />
                                <span className="truncate font-medium">
                                    {s.id}
                                </span>
                                {s.approval && (
                                    <Hand
                                        className="size-3.5 text-amber-600"
                                        aria-label="needs approval"
                                    />
                                )}
                                {(s.errors ?? 0) > 0 && (
                                    <TriangleAlert
                                        className="size-4 text-red-600"
                                        aria-label="has problems"
                                    />
                                )}
                                {s.state !== undefined && (
                                    <span className="ml-auto">
                                        <StateBadge state={s.state} />
                                    </span>
                                )}
                            </span>
                            <span className="truncate font-mono text-xs text-muted-foreground">
                                {s.sub}
                                {s.needs.length > 0 &&
                                    ` · needs ${s.needs.join(', ')}`}
                            </span>
                            {s.extra && (
                                <span className="text-xs text-muted-foreground">
                                    {s.extra}
                                </span>
                            )}
                        </button>
                    </li>
                );
            })}
        </ul>
        {(hidden > 0 || count > STEP_LIST_PAGE) && (
            <div className="flex items-center gap-2">
                {hidden > 0 && (
                    <Button
                        variant="outline"
                        size="sm"
                        data-test="step-list-more"
                        onClick={() => setShown(count + STEP_LIST_PAGE)}
                    >
                        <ChevronsDown className="size-4" /> Show{' '}
                        {Math.min(STEP_LIST_PAGE, hidden)} more
                    </Button>
                )}
                {count > STEP_LIST_PAGE && (
                    <Button
                        variant="ghost"
                        size="sm"
                        onClick={() => setShown(STEP_LIST_PAGE)}
                    >
                        <ChevronsUp className="size-4" /> Show fewer
                    </Button>
                )}
                <span className="ml-auto text-xs text-muted-foreground">
                    {Math.min(count, items.length)} of {items.length}
                </span>
            </div>
        )}
        </div>
    );
}
