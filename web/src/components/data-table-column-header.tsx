import { flexRender } from '@tanstack/react-table';
import type { Header } from '@tanstack/react-table';
import { ArrowDown, ArrowUp, ArrowUpDown, ListFilter, X } from 'lucide-react';
import { useState } from 'react';
import type { ColumnFacet } from '@/components/data-table';
import { Button } from '@/components/ui/button';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuRadioGroup,
    DropdownMenuRadioItem,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import { cn } from '@/lib/utils';

/**
 * The Excel-style column header every admin table shares (ported from
 * store-react's DataTableColumnHeader, radianceph#54): clicking a sortable
 * column's name opens ONE menu, Sort ascending / Sort descending, and Clear
 * sort once it is sorted. A column with a filter (meta.facet) lists its
 * values in the same menu, with how many rows have each (a search box when
 * there are many), and Clear filter. An arrow on the header says how it is
 * sorted, a dot that it is filtered. A column that does neither shows its
 * name as it is.
 */
export function DataTableColumnHeader<TData, TValue>({
    header,
}: {
    header: Header<TData, TValue>;
}) {
    // TanStack's header is the same object after a sort: the React Compiler must not keep its first render (the
    // arrow and Clear sort stayed unsorted after sorting)
    'use no memo';

    const column = header.column;
    const label = header.isPlaceholder
        ? null
        : flexRender(column.columnDef.header, header.getContext());
    const facet = column.columnDef.meta?.facet;
    const canSort = column.getCanSort();

    if (!canSort && !facet) {
        return <>{label}</>;
    }

    const sorted = column.getIsSorted();
    const filtered = facet !== undefined && facet.value !== '';

    return (
        <DropdownMenu>
            <DropdownMenuTrigger asChild>
                <Button
                    variant="ghost"
                    size="sm"
                    className={cn(
                        '-ml-2 h-7 gap-1 px-2 text-xs font-medium data-[state=open]:bg-accent',
                        (sorted !== false || filtered) && 'text-foreground',
                    )}
                    data-testid={`datatable-header-${column.id}`}
                >
                    {label}
                    {filtered && (
                        <span
                            className="size-1.5 rounded-full bg-primary"
                            aria-label="filtered"
                        />
                    )}
                    {canSort &&
                        (sorted === 'asc' ? (
                            <ArrowUp className="size-3" />
                        ) : sorted === 'desc' ? (
                            <ArrowDown className="size-3" />
                        ) : (
                            <ArrowUpDown className="size-3 opacity-50" />
                        ))}
                </Button>
            </DropdownMenuTrigger>
            {/* a sort-only column's menu is exactly as it was; a filter makes it wider */}
            <DropdownMenuContent
                align="start"
                className={facet ? 'min-w-56' : 'min-w-48'}
            >
                {canSort && (
                    <>
                        <DropdownMenuItem
                            data-testid={`sort-asc-${column.id}`}
                            className={cn(sorted === 'asc' && 'font-medium')}
                            onSelect={() => column.toggleSorting(false)}
                        >
                            <ArrowUp className="size-4" />
                            Sort ascending
                        </DropdownMenuItem>
                        <DropdownMenuItem
                            data-testid={`sort-desc-${column.id}`}
                            className={cn(sorted === 'desc' && 'font-medium')}
                            onSelect={() => column.toggleSorting(true)}
                        >
                            <ArrowDown className="size-4" />
                            Sort descending
                        </DropdownMenuItem>
                        {sorted !== false && (
                            <>
                                <DropdownMenuSeparator />
                                <DropdownMenuItem
                                    data-testid={`sort-clear-${column.id}`}
                                    onSelect={() => column.clearSorting()}
                                >
                                    <X className="size-4" />
                                    Clear sort
                                </DropdownMenuItem>
                            </>
                        )}
                    </>
                )}
                {facet && (
                    <>
                        {canSort && <DropdownMenuSeparator />}
                        <FacetItems facet={facet} />
                    </>
                )}
            </DropdownMenuContent>
        </DropdownMenu>
    );
}

/** A column's values to show only one of, with their counts */
function FacetItems({ facet }: { facet: ColumnFacet }) {
    const [find, setFind] = useState('');
    const words = find.trim().toLowerCase();
    const shown = words
        ? facet.options.filter((o) => o.label.toLowerCase().includes(words))
        : facet.options;

    return (
        <>
            <DropdownMenuLabel className="flex items-center gap-1.5 text-xs font-medium text-muted-foreground">
                <ListFilter className="size-3.5" />
                Show only
            </DropdownMenuLabel>
            {facet.options.length > 8 && (
                <div className="px-1 pb-1">
                    <Input
                        value={find}
                        onChange={(e) => setFind(e.target.value)}
                        // the menu's own type-to-jump must not take the letters
                        onKeyDown={(e) => e.stopPropagation()}
                        placeholder="Find…"
                        aria-label="Find a value"
                        className="h-8"
                        data-unsaved="ignore"
                    />
                </div>
            )}
            <div className="scroll-thin max-h-64 overflow-y-auto">
                <DropdownMenuRadioGroup
                    value={facet.value}
                    onValueChange={facet.onChange}
                >
                    {shown.map((o) => (
                        <DropdownMenuRadioItem
                            key={o.value}
                            value={o.value}
                            data-testid={`facet-option-${o.value}`}
                        >
                            <span className="min-w-0 flex-1 truncate">
                                {o.label}
                            </span>
                            {o.count !== undefined && (
                                <span className="ml-3 text-xs text-muted-foreground tabular-nums">
                                    {o.count.toLocaleString('en-US')}
                                </span>
                            )}
                        </DropdownMenuRadioItem>
                    ))}
                </DropdownMenuRadioGroup>
                {shown.length === 0 && (
                    <p className="px-2 py-1.5 text-sm text-muted-foreground">
                        No match
                    </p>
                )}
            </div>
            {facet.value !== '' && (
                <>
                    <DropdownMenuSeparator />
                    <DropdownMenuItem onSelect={() => facet.onChange('')}>
                        <X className="size-4" />
                        Clear filter
                    </DropdownMenuItem>
                </>
            )}
        </>
    );
}
