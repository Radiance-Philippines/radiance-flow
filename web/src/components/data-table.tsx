import { router } from '@/lib/router';
import {
    flexRender,
    getCoreRowModel,
    useReactTable,
} from '@tanstack/react-table';
import type {
    ColumnDef,
    RowData,
    SortingState,
    Updater,
} from '@tanstack/react-table';
import {
    ArrowDown,
    ArrowUp,
    ArrowUpDown,
    CheckCheck,
    ChevronsLeft,
    ChevronsRight,
    Inbox,
    ListChecks,
    Search,
    SearchX,
    Square,
    SquareCheck,
    X,
} from 'lucide-react';
import type { MouseEvent as ReactMouseEvent, ReactNode } from 'react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { DataTableColumnHeader } from '@/components/data-table-column-header';
import { DataTableSkeleton } from '@/components/data-table-skeleton';
import { Button } from '@/components/ui/button';
import { Checkbox } from '@/components/ui/checkbox';
import {
    DropdownMenu,
    DropdownMenuContent,
    DropdownMenuItem,
    DropdownMenuLabel,
    DropdownMenuSeparator,
    DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { Input } from '@/components/ui/input';
import {
    Pagination,
    PaginationContent,
    PaginationEllipsis,
    PaginationItem,
    PaginationLink,
    PaginationNext,
    PaginationPrevious,
} from '@/components/ui/pagination';
import {
    Select,
    SelectContent,
    SelectItem,
    SelectTrigger,
    SelectValue,
} from '@/components/ui/select';
import {
    Sheet,
    SheetContent,
    SheetDescription,
    SheetHeader,
    SheetTitle,
    SheetTrigger,
} from '@/components/ui/sheet';
import { Spinner } from '@/components/ui/spinner';
import {
    Table,
    TableBody,
    TableCell,
    TableHead,
    TableHeader,
    TableRow,
} from '@/components/ui/table';
import { useIsMobile } from '@/hooks/use-mobile';
import { cn, SEARCH_DEBOUNCE_MS } from '@/lib/utils';

/*
 * THE admin table (radianceph#54; owner, 2026-11-08: "bakit laging walang
 * paginations yung table sa admin radiance ph ha"). Every list screen uses it,
 * ported from store-react's DataTable (the owner's baseline):
 *
 *  - a search box that waits SEARCH_DEBOUNCE_MS after the last key;
 *  - Excel-style column headers (click a name: Sort ascending / descending);
 *  - a footer: "Showing 11–20 of 2,277", rows per page (10/25/50/100), pages;
 *  - "No … yet" only when nothing is filtered; "No results" + Clear otherwise;
 *  - compact cards on phones (renderCard), with a bottom sheet to sort;
 *  - a skeleton while a deferred list is on its way;
 *  - opt-in (radianceph#73): a column's filter in its header menu
 *    (meta.facet), rows picked with checkboxes and bulk buttons above the
 *    footer (selection, with "Select all N"), and freeze panes
 *    (pinLeadingColumn: the header and the first column stay put).
 *
 * Two ways to feed it:
 *
 *  SERVER  `page={paged}`: one page from App\Support\Tables\ListQuery (the
 *          database). Each change is an Inertia visit (preserveState,
 *          preserveScroll) that sets ?page, per_page, sort, dir, q, with the
 *          list's prefix; `only` reloads just these props.
 *  CLIENT  `rows={all}`: rows that don't come from the database (a file,
 *          Google, the hub, a query's grid); paged, sorted and searched here,
 *          the same footer, the state kept in the URL the same way.
 *
 * Columns are TanStack column defs; a column sorts only with
 * `enableSorting: true` (a server list must also allow it in ListQuery).
 */

declare module '@tanstack/react-table' {
    // oxlint-disable-next-line no-unused-vars
    interface ColumnMeta<TData extends RowData, TValue> {
        /** Classes for the column's cells (and its header, unless headerClassName). */
        className?: string;
        headerClassName?: string;
        /** Its name in the Sort menu of cards, when the header isn't a string. */
        label?: string;
        /** A client list: what it sorts by, when not the accessor's value. */
        sortValue?: (row: TData) => unknown;
        /** A filter in the column's header menu (the page keeps its value, e.g. in the address). */
        facet?: ColumnFacet;
    }
}

/**
 * A column's filter, picked in its Excel-style header menu beside Sort: one of
 * its values (with how many rows have each), or all of them.
 */
export type ColumnFacet = {
    options: { value: string; label: string; count?: number }[];
    /** The value picked ('' = every row). */
    value: string;
    onChange: (value: string) => void;
};

/** What a card is handed when the list's rows can be picked. */
export type CardContext = {
    selectable: boolean;
    selected: boolean;
    toggle: () => void;
};

/** What is picked: the rows' ids, or every row the list shows (on every page). */
export type Picked = { ids: string[]; all: boolean; count: number };

/** Rows picked with a checkbox, and what can be done to them (the footer's buttons). */
export type Selection = {
    selected: string[];
    onChange: (ids: string[]) => void;
    /** Every row the list shows, on every page, is picked (a server list: the page acts on its filters). */
    all?: boolean;
    onAll?: (all: boolean) => void;
    actions: (picked: Picked) => ReactNode;
};

export type PageMeta = {
    page: number;
    lastPage: number;
    perPage: number;
    total: number;
    from: number | null;
    to: number | null;
};

/** What the list was asked for and got (ListQuery::applied()). */
export type AppliedQuery = {
    q: string;
    sort: string | null;
    dir: 'asc' | 'desc';
    perPage: number;
    prefix: string;
};

/** One page of a list, as ListQuery::paginate() gives it. */
export type Paged<T> = { data: T[]; meta: PageMeta; query: AppliedQuery };

export const PAGE_SIZES = [10, 25, 50, 100] as const;

type Sort = { id: string; dir: 'asc' | 'desc' } | null;

type Params = Record<string, string | number | null | undefined>;

/** The current URL with these query parameters set ('' or null removes one, undefined leaves it). */
function withParams(params: Params): string {
    const url = new URL(window.location.href);

    for (const [key, value] of Object.entries(params)) {
        if (value === undefined) {
            continue;
        }

        if (value === null || value === '') {
            url.searchParams.delete(key);
        } else {
            url.searchParams.set(key, String(value));
        }
    }

    return `${url.pathname}${url.search}${url.hash}`;
}

/**
 * Reload a server list with these parameters set (a page's own filter, say),
 * back on its first page. `only`: the props to reload.
 */
export function visitList(
    params: Params,
    { only, prefix = '' }: { only?: string[]; prefix?: string } = {},
): void {
    router.get(
        withParams({ ...params, [`${prefix}page`]: null }),
        {},
        { preserveState: true, preserveScroll: true, replace: true, only },
    );
}

function readUrl(prefix: string, fallback: { sort: Sort; perPage: number }) {
    const search =
        typeof window === 'undefined'
            ? new URLSearchParams()
            : new URL(window.location.href).searchParams;
    const page = Number.parseInt(search.get(`${prefix}page`) ?? '', 10);
    const perPage = Number.parseInt(search.get(`${prefix}per_page`) ?? '', 10);
    const sort = search.get(`${prefix}sort`);

    return {
        page: Number.isFinite(page) && page > 0 ? page : 1,
        perPage: (PAGE_SIZES as readonly number[]).includes(perPage)
            ? perPage
            : fallback.perPage,
        sort: sort
            ? {
                  id: sort,
                  dir: (search.get(`${prefix}dir`) === 'desc'
                      ? 'desc'
                      : 'asc') as 'asc' | 'desc',
              }
            : fallback.sort,
        q: search.get(`${prefix}q`) ?? '',
    };
}

function columnId<T>(column: ColumnDef<T, unknown>): string {
    const key = (column as { accessorKey?: unknown }).accessorKey;

    return column.id ?? (typeof key === 'string' ? key : '');
}

function columnValue<T>(column: ColumnDef<T, unknown>, row: T): unknown {
    if (column.meta?.sortValue) {
        return column.meta.sortValue(row);
    }

    const fn = (column as { accessorFn?: (row: T, index: number) => unknown })
        .accessorFn;

    if (fn) {
        return fn(row, 0);
    }

    const key = (column as { accessorKey?: unknown }).accessorKey;

    return typeof key === 'string'
        ? key
              .split('.')
              .reduce<unknown>(
                  (value, part) =>
                      value && typeof value === 'object'
                          ? (value as Record<string, unknown>)[part]
                          : undefined,
                  row,
              )
        : undefined;
}

function asText(value: unknown): string {
    if (value === null || value === undefined) {
        return '';
    }

    if (Array.isArray(value)) {
        return value.map(asText).join(' ');
    }

    if (typeof value === 'boolean') {
        return value ? 'yes' : 'no';
    }

    if (typeof value === 'string' || typeof value === 'number') {
        return String(value);
    }

    return '';
}

/** Blanks last either way; numbers as numbers; words without case, 2 before 10. */
function compare(a: unknown, b: unknown): number {
    const blankA = a === null || a === undefined || a === '';
    const blankB = b === null || b === undefined || b === '';

    if (blankA || blankB) {
        return blankA === blankB ? 0 : blankA ? 1 : -1;
    }

    if (typeof a === 'number' && typeof b === 'number') {
        return a - b;
    }

    if (typeof a === 'boolean' && typeof b === 'boolean') {
        return Number(a) - Number(b);
    }

    return asText(a).localeCompare(asText(b), undefined, {
        numeric: true,
        sensitivity: 'base',
    });
}

const count = (n: number) => n.toLocaleString('en-US');

/** First, last, and a window around the current page; 'gap' where pages are left out. */
function pageList(current: number, last: number): (number | 'gap')[] {
    if (last <= 7) {
        return Array.from({ length: last }, (_, i) => i + 1);
    }

    const left = Math.max(2, current - 1);
    const right = Math.min(last - 1, current + 1);
    const items: (number | 'gap')[] = [1];

    if (left > 2) {
        items.push('gap');
    }

    for (let page = left; page <= right; page++) {
        items.push(page);
    }

    if (right < last - 1) {
        items.push('gap');
    }

    items.push(last);

    return items;
}

/** A plain click on a row's empty space, not on something in it that's already a control. */
function activates(event: ReactMouseEvent<HTMLElement>): boolean {
    if (
        event.button !== 0 ||
        event.metaKey ||
        event.ctrlKey ||
        event.shiftKey ||
        event.altKey
    ) {
        return false;
    }

    const target = event.target as HTMLElement | null;

    if (
        target?.closest(
            'a, button, input, select, textarea, label, [role="button"], [role="checkbox"], [role="menuitem"], [contenteditable="true"], [data-no-row-click]',
        )
    ) {
        return false;
    }

    return !window.getSelection()?.toString();
}

/**
 * The search box. It keeps what is typed itself and tells the list once,
 * SEARCH_DEBOUNCE_MS after the last key, so typing never waits on the list.
 */
function DataTableSearch({
    applied,
    onSearch,
    placeholder,
}: {
    applied: string;
    onSearch: (value: string) => void;
    placeholder: string;
}) {
    const [value, setValue] = useState(applied);
    const sent = useRef(applied);

    // a change from outside (Clear) is taken; the echo of our own search is not
    useEffect(() => {
        if (applied !== sent.current) {
            sent.current = applied;
            setValue(applied);
        }
    }, [applied]);

    useEffect(() => {
        if (value.trim() === sent.current.trim()) {
            return;
        }

        const timer = setTimeout(() => {
            sent.current = value;
            onSearch(value.trim());
        }, SEARCH_DEBOUNCE_MS);

        return () => clearTimeout(timer);
    }, [value, onSearch]);

    return (
        <div className="relative w-full @xl/datatable:max-w-xs">
            <Search className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
            <Input
                type="search"
                value={value}
                onChange={(event) => setValue(event.target.value)}
                placeholder={placeholder}
                aria-label={placeholder}
                className="pr-9 pl-8 [&::-webkit-search-cancel-button]:hidden"
                data-testid="datatable-search"
            />
            {value !== '' && (
                <button
                    type="button"
                    onClick={() => {
                        setValue('');
                        sent.current = '';
                        onSearch('');
                    }}
                    aria-label="Clear search"
                    data-testid="datatable-search-clear"
                    className="absolute top-1/2 right-2 flex size-6 -translate-y-1/2 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                >
                    <X className="size-4" />
                </button>
            )}
        </div>
    );
}

/** Cards have no column headers: their Sort is a menu (a bottom sheet on phones). */
function SortControl({
    options,
    sort,
    onSort,
    mobile,
}: {
    options: { id: string; label: string }[];
    sort: Sort;
    onSort: (sort: Sort) => void;
    mobile: boolean;
}) {
    const [open, setOpen] = useState(false);
    const current = options.find((o) => o.id === sort?.id);
    const trigger = (
        <Button
            variant="outline"
            size="sm"
            className="h-9 gap-1.5"
            data-testid="datatable-sort"
        >
            {sort?.dir === 'desc' ? (
                <ArrowDown className="size-4" />
            ) : sort ? (
                <ArrowUp className="size-4" />
            ) : (
                <ArrowUpDown className="size-4" />
            )}
            {current ? current.label : 'Sort'}
        </Button>
    );

    if (mobile) {
        return (
            <Sheet open={open} onOpenChange={setOpen}>
                <SheetTrigger asChild>{trigger}</SheetTrigger>
                <SheetContent side="bottom" className="rounded-t-2xl pb-6">
                    <SheetHeader>
                        <SheetTitle>Sort</SheetTitle>
                        <SheetDescription>
                            Which comes first in the list.
                        </SheetDescription>
                    </SheetHeader>
                    <div className="flex flex-col gap-1 px-4">
                        {options.map((o) =>
                            (['asc', 'desc'] as const).map((dir) => {
                                const on =
                                    sort?.id === o.id && sort.dir === dir;

                                return (
                                    <Button
                                        key={`${o.id}-${dir}`}
                                        variant={on ? 'secondary' : 'ghost'}
                                        className="h-11 justify-start gap-2"
                                        onClick={() => {
                                            onSort({ id: o.id, dir });
                                            setOpen(false);
                                        }}
                                    >
                                        {dir === 'asc' ? (
                                            <ArrowUp className="size-4" />
                                        ) : (
                                            <ArrowDown className="size-4" />
                                        )}
                                        {o.label}
                                        <span className="text-muted-foreground">
                                            {dir === 'asc'
                                                ? 'ascending'
                                                : 'descending'}
                                        </span>
                                    </Button>
                                );
                            }),
                        )}
                        {sort && (
                            <Button
                                variant="ghost"
                                className="h-11 justify-start gap-2"
                                onClick={() => {
                                    onSort(null);
                                    setOpen(false);
                                }}
                            >
                                <X className="size-4" />
                                Clear sort
                            </Button>
                        )}
                    </div>
                </SheetContent>
            </Sheet>
        );
    }

    return (
        <DropdownMenu>
            <DropdownMenuTrigger asChild>{trigger}</DropdownMenuTrigger>
            <DropdownMenuContent align="end" className="min-w-52">
                <DropdownMenuLabel>Sort</DropdownMenuLabel>
                {options.map((o) =>
                    (['asc', 'desc'] as const).map((dir) => (
                        <DropdownMenuItem
                            key={`${o.id}-${dir}`}
                            className={cn(
                                sort?.id === o.id &&
                                    sort.dir === dir &&
                                    'font-medium',
                            )}
                            onSelect={() => onSort({ id: o.id, dir })}
                        >
                            {dir === 'asc' ? (
                                <ArrowUp className="size-4" />
                            ) : (
                                <ArrowDown className="size-4" />
                            )}
                            {o.label}
                            <span className="text-muted-foreground">
                                {dir === 'asc' ? 'ascending' : 'descending'}
                            </span>
                        </DropdownMenuItem>
                    )),
                )}
                {sort && (
                    <>
                        <DropdownMenuSeparator />
                        <DropdownMenuItem onSelect={() => onSort(null)}>
                            <X className="size-4" />
                            Clear sort
                        </DropdownMenuItem>
                    </>
                )}
            </DropdownMenuContent>
        </DropdownMenu>
    );
}

function Pager({
    page,
    lastPage,
    disabled = false,
    onPage,
}: {
    page: number;
    lastPage: number;
    disabled?: boolean;
    onPage: (page: number) => void;
}) {
    const first = page <= 1 || disabled;
    const last = page >= lastPage || disabled;

    return (
        <Pagination
            className="mx-0 w-auto"
            data-testid="datatable-pager"
            data-page={page}
            data-page-count={lastPage}
        >
            <PaginationContent>
                <PaginationItem>
                    <PaginationLink
                        aria-label="First page"
                        disabled={first}
                        onClick={() => onPage(1)}
                    >
                        <ChevronsLeft className="size-4" />
                    </PaginationLink>
                </PaginationItem>
                <PaginationItem>
                    <PaginationPrevious
                        disabled={first}
                        onClick={() => onPage(page - 1)}
                        data-testid="datatable-previous"
                    />
                </PaginationItem>
                {/* the room the list has, not the window's: a narrow card gets "2 / 9", a wide one the pages */}
                <PaginationItem className="@3xl/datatable:hidden">
                    <span className="px-2 text-sm whitespace-nowrap text-muted-foreground tabular-nums">
                        {count(page)} / {count(lastPage)}
                    </span>
                </PaginationItem>
                {pageList(page, lastPage).map((item, index) =>
                    item === 'gap' ? (
                        <PaginationItem
                            key={`gap-${index}`}
                            className="hidden @3xl/datatable:list-item"
                        >
                            <PaginationEllipsis />
                        </PaginationItem>
                    ) : (
                        <PaginationItem
                            key={item}
                            className="hidden @3xl/datatable:list-item"
                        >
                            <PaginationLink
                                aria-label={`Page ${item}`}
                                isActive={item === page}
                                disabled={disabled}
                                onClick={() => onPage(item)}
                                className="tabular-nums"
                            >
                                {item}
                            </PaginationLink>
                        </PaginationItem>
                    ),
                )}
                <PaginationItem>
                    <PaginationNext
                        disabled={last}
                        onClick={() => onPage(page + 1)}
                        data-testid="datatable-next"
                    />
                </PaginationItem>
                <PaginationItem>
                    <PaginationLink
                        aria-label="Last page"
                        disabled={last}
                        onClick={() => onPage(lastPage)}
                    >
                        <ChevronsRight className="size-4" />
                    </PaginationLink>
                </PaginationItem>
            </PaginationContent>
        </Pagination>
    );
}

/**
 * The list footer every admin table shares: "Showing 11–20 of 2,277", rows
 * per page (10/25/50/100) and the pages. The DataTable draws it; a list paged
 * by someone else (ribs-dbapi's rows) draws the same one with its own numbers.
 * It follows the room it has: stacked with "2 / 9" when narrow.
 */
export function DataTableFooter({
    showing,
    busy = false,
    page,
    lastPage,
    perPage,
    perPageLabel = 'Rows per page',
    onPage,
    onPerPage,
    testid = 'datatable-footer',
}: {
    showing: ReactNode;
    busy?: boolean;
    page: number;
    lastPage: number;
    perPage: number;
    perPageLabel?: string;
    onPage: (page: number) => void;
    onPerPage: (perPage: number) => void;
    testid?: string;
}) {
    return (
        <div className="@container/datatable w-full min-w-0">
            <div
                className="flex flex-col gap-3 @2xl/datatable:flex-row @2xl/datatable:flex-wrap @2xl/datatable:items-center @2xl/datatable:justify-between"
                data-testid={testid}
            >
                <p
                    className="flex items-center gap-2 text-sm text-muted-foreground tabular-nums"
                    data-testid="datatable-showing"
                >
                    {busy && <Spinner className="size-4" />}
                    {showing}
                </p>
                <div className="flex flex-wrap items-center justify-between gap-3 @2xl/datatable:gap-6">
                    <div className="flex items-center gap-2 text-sm">
                        <span className="text-muted-foreground">
                            {perPageLabel}
                        </span>
                        <Select
                            value={String(perPage)}
                            onValueChange={(v) => onPerPage(Number(v))}
                        >
                            <SelectTrigger
                                className="h-8 w-[4.75rem]"
                                aria-label={perPageLabel}
                                data-testid="datatable-per-page"
                            >
                                <SelectValue />
                            </SelectTrigger>
                            <SelectContent side="top">
                                {PAGE_SIZES.map((n) => (
                                    <SelectItem key={n} value={String(n)}>
                                        {n}
                                    </SelectItem>
                                ))}
                            </SelectContent>
                        </Select>
                    </div>
                    {lastPage > 1 && (
                        <Pager
                            page={page}
                            lastPage={lastPage}
                            disabled={busy}
                            onPage={onPage}
                        />
                    )}
                </div>
            </div>
        </div>
    );
}

/**
 * Above the footer while rows are picked: how many, "Select all N" (every
 * page) once the whole page is picked, Clear selected, and the page's own
 * buttons for them (archive, restore ...).
 */
function SelectionBar({
    selection,
    total,
    pageCount,
    noun,
    onClear,
}: {
    selection: Selection;
    total: number;
    pageCount: number;
    noun: [string, string];
    onClear: () => void;
}) {
    const n = selection.all ? total : selection.selected.length;
    const canAll =
        !selection.all &&
        selection.onAll !== undefined &&
        pageCount > 0 &&
        selection.selected.length >= pageCount &&
        total > selection.selected.length;

    return (
        <div
            className="flex flex-wrap items-center gap-x-3 gap-y-2 rounded-xl border bg-muted/40 px-3 py-2 text-sm"
            data-testid="datatable-selection"
            role="status"
        >
            <span className="flex items-center gap-1.5 font-medium tabular-nums">
                <ListChecks className="size-4 text-muted-foreground" />
                {selection.all
                    ? `All ${count(total)} ${total === 1 ? noun[0] : noun[1]} selected`
                    : `${count(n)} selected`}
            </span>
            {canAll && (
                <Button
                    variant="ghost"
                    size="sm"
                    onClick={() => selection.onAll?.(true)}
                    data-testid="datatable-select-all"
                >
                    <CheckCheck />
                    Select all {count(total)}
                </Button>
            )}
            <Button variant="ghost" size="sm" onClick={onClear}>
                <X />
                Clear selected
            </Button>
            <div className="flex flex-wrap items-center gap-2 sm:ml-auto">
                {selection.actions({
                    ids: selection.selected,
                    all: selection.all === true,
                    count: n,
                })}
            </div>
        </div>
    );
}

type Common<T> = {
    // the cells' value types differ column to column
    // oxlint-disable-next-line no-explicit-any
    columns: ColumnDef<T, any>[];
    getRowId?: (row: T, index: number) => string;
    /** A search box (default on). */
    search?: boolean;
    searchPlaceholder?: string;
    /** "Showing 1–25 of 2,277 medicines": [one, many]. */
    noun?: [string, string];
    /** The list has nothing at all (shown only when nothing is searched or filtered). */
    empty?: ReactNode;
    /** The page's own filters are narrowing the list (so empty means "no results"). */
    filtersActive?: boolean;
    /**
     * Clear the page's own filters. A server list hands over the search's
     * reset too, so one visit clears both.
     */
    onClearFilters?: (reset: Params) => void;
    /** The page's own filters, beside the search. */
    toolbar?: ReactNode;
    /** Buttons at the toolbar's end (Add, Export). */
    actions?: ReactNode;
    /** A row as a card: on phones always (compact), and on every size with layout="cards". */
    renderCard?: (row: T, ctx: CardContext) => ReactNode;
    /** Rows can be picked (a checkbox column; a card gets ctx.toggle), with bulk actions above the footer. */
    selection?: Selection;
    /**
     * Freeze panes: the header stays on top while the rows scroll (the table
     * gets its own scroll), and the first column (with the checkboxes) stays
     * put while it scrolls sideways.
     */
    pinLeadingColumn?: boolean;
    /**
     * Cards (renderCard) whenever the list itself is narrower than this many
     * pixels, not only on phones: a tablet with the sidebar open leaves a
     * wide table no room.
     */
    cardsBelow?: number;
    /** 'cards': tiles on every size (a collection), sorted from a Sort menu. */
    layout?: 'table' | 'cards';
    cardsClassName?: string;
    onRowClick?: (row: T) => void;
    rowClassName?: (row: T) => string | undefined;
    /** Under the rows (a total, an Add form). */
    footer?: ReactNode;
    testid?: string;
    className?: string;
};

type ServerProps<T> = Common<T> & {
    /** One page from ListQuery (undefined while a deferred prop loads: the skeleton). */
    page: Paged<T> | undefined;
    /** The props a change reloads (Inertia partial reload); all when left out. */
    only?: string[];
};

type ClientProps<T> = Common<T> & {
    /** Every row, in the list's own order (undefined while loading: the skeleton). */
    rows: T[] | undefined;
    /** A row's text for the search (default: its columns' values). */
    searchText?: (row: T) => string;
    sort?: Sort;
    perPage?: (typeof PAGE_SIZES)[number];
    /** Keeps two lists on one screen apart in the URL: ?devices_page=2. */
    prefix?: string;
};

export type DataTableProps<T> = ServerProps<T> | ClientProps<T>;

export function DataTable<T>(props: DataTableProps<T>) {
    'use no memo'; // TanStack's table object is mutable: the React Compiler must not cache what it renders

    const {
        columns: given,
        getRowId,
        search = true,
        searchPlaceholder = 'Search…',
        noun = ['row', 'rows'],
        empty,
        filtersActive = false,
        onClearFilters,
        toolbar,
        actions,
        renderCard,
        selection,
        pinLeadingColumn = false,
        cardsBelow,
        layout = 'table',
        cardsClassName,
        onRowClick,
        rowClassName,
        footer,
        testid,
        className,
    } = props;
    // TanStack sorts only a column with an accessor: a sortable column without one (its cell drawn by hand) reads
    // its meta.sortValue, so its header still opens the sort menu
    const columns = useMemo(
        () =>
            given.map((c) =>
                c.enableSorting &&
                !('accessorFn' in c && c.accessorFn) &&
                !('accessorKey' in c && c.accessorKey)
                    ? {
                          ...c,
                          accessorFn: (row: T) =>
                              c.meta?.sortValue?.(row) ?? null,
                      }
                    : c,
            ),
        [given],
    );
    // a client list passes `rows` (undefined while it loads), a server list `page`
    const server = !('rows' in props);
    const mobile = useIsMobile();
    const top = useRef<HTMLDivElement>(null);
    const [narrow, setNarrow] = useState(false);
    const [busy, setBusy] = useState(false);

    // CLIENT state, from the URL first
    const clientPrefix = 'rows' in props ? (props.prefix ?? '') : '';
    const [client, setClient] = useState(() =>
        'rows' in props
            ? readUrl(clientPrefix, {
                  sort: props.sort ?? null,
                  perPage: props.perPage ?? 25,
              })
            : { page: 1, perPage: 25, sort: null as Sort, q: '' },
    );

    const allRows = 'rows' in props ? props.rows : undefined;
    const searchText = 'rows' in props ? props.searchText : undefined;

    const clientView = useMemo(() => {
        if (allRows === undefined) {
            return null;
        }

        const words = client.q.toLowerCase().split(/\s+/).filter(Boolean);
        const text =
            searchText ??
            ((row: T) =>
                columns.map((c) => asText(columnValue(c, row))).join(' '));
        let rows = allRows;

        if (words.length > 0) {
            rows = rows.filter((row) => {
                const haystack = text(row).toLowerCase();

                return words.every((word) => haystack.includes(word));
            });
        }

        const sortColumn = client.sort
            ? columns.find((c) => columnId(c) === client.sort?.id)
            : undefined;

        if (client.sort && sortColumn) {
            const sign = client.sort.dir === 'desc' ? -1 : 1;
            rows = rows
                .map((row, index) => ({
                    row,
                    index,
                    value: columnValue(sortColumn, row),
                }))
                .sort((a, b) => {
                    const blankA =
                        a.value === null ||
                        a.value === undefined ||
                        a.value === '';
                    const blankB =
                        b.value === null ||
                        b.value === undefined ||
                        b.value === '';
                    const order =
                        blankA || blankB
                            ? compare(a.value, b.value)
                            : compare(a.value, b.value) * sign;

                    return order !== 0 ? order : a.index - b.index;
                })
                .map((entry) => entry.row);
        }

        const total = rows.length;
        const lastPage = Math.max(1, Math.ceil(total / client.perPage));
        const page = Math.min(client.page, lastPage);
        const start = (page - 1) * client.perPage;
        const data = rows.slice(start, start + client.perPage);

        return {
            data,
            meta: {
                page,
                lastPage,
                perPage: client.perPage,
                total,
                from: data.length ? start + 1 : null,
                to: data.length ? start + data.length : null,
            },
            query: {
                q: client.q,
                sort: client.sort?.id ?? null,
                dir: client.sort?.dir ?? 'asc',
                perPage: client.perPage,
                prefix: clientPrefix,
            },
        } satisfies Paged<T>;
    }, [allRows, searchText, client, columns, clientPrefix]);

    const fresh: Paged<T> | undefined =
        'rows' in props ? (clientView ?? undefined) : props.page;
    // A form inside a row posts, the server redirects back, and the deferred list is undefined again until its
    // second request: keep the last page on screen meanwhile (dimmed), so the rows and an open dialog in one of them
    // (its validation errors) stay mounted instead of flashing to the skeleton.
    const [kept, setKept] = useState<Paged<T> | undefined>(fresh);

    if (fresh !== undefined && fresh !== kept) {
        setKept(fresh);
    }

    const view = fresh ?? kept;
    const stale = fresh === undefined && kept !== undefined;
    const prefix = view?.query.prefix ?? '';
    const sorting: SortingState =
        view?.query.sort != null
            ? [{ id: view.query.sort, desc: view.query.dir === 'desc' }]
            : [];

    /** The list's top back in view after a page change, if it scrolled away. */
    const toTop = () => {
        const el = top.current;

        if (el && el.getBoundingClientRect().top < 0) {
            el.scrollIntoView({ behavior: 'smooth', block: 'start' });
        }
    };

    type Change = {
        page?: number;
        perPage?: number;
        sort?: Sort;
        q?: string;
    };

    const change = (next: Change) => {
        if (!server) {
            const merged = {
                page: next.page ?? 1,
                perPage: next.perPage ?? client.perPage,
                sort: next.sort !== undefined ? next.sort : client.sort,
                q: next.q ?? client.q,
            };
            setClient(merged);

            if (typeof window !== 'undefined') {
                router.replace({
                    url: withParams({
                        [`${prefix}page`]: merged.page > 1 ? merged.page : null,
                        [`${prefix}per_page`]:
                            next.perPage !== undefined
                                ? merged.perPage
                                : undefined,
                        [`${prefix}sort`]: merged.sort?.id ?? null,
                        [`${prefix}dir`]: merged.sort?.dir ?? null,
                        [`${prefix}q`]: merged.q,
                    }),
                    preserveScroll: true,
                    preserveState: true,
                });
            }

            if (next.page !== undefined) {
                toTop();
            }

            return;
        }

        const params: Params = {
            [`${prefix}page`]:
                next.page !== undefined && next.page > 1 ? next.page : null,
        };

        if (next.q !== undefined) {
            params[`${prefix}q`] = next.q;
        }

        if (next.sort !== undefined) {
            params[`${prefix}sort`] = next.sort?.id ?? null;
            params[`${prefix}dir`] = next.sort?.dir ?? null;
        }

        if (next.perPage !== undefined) {
            params[`${prefix}per_page`] = next.perPage;
        }

        router.get(
            withParams(params),
            {},
            {
                preserveState: true,
                preserveScroll: true,
                replace: next.q !== undefined,
                only: 'only' in props ? props.only : undefined,
                onStart: () => setBusy(true),
                onFinish: () => setBusy(false),
                onSuccess: () => {
                    if (next.page !== undefined) {
                        toTop();
                    }
                },
            },
        );
    };

    const onSortingChange = (updater: Updater<SortingState>) => {
        const next = typeof updater === 'function' ? updater(sorting) : updater;
        change({
            sort: next[0]
                ? { id: next[0].id, dir: next[0].desc ? 'desc' : 'asc' }
                : null,
        });
    };

    // picking rows: a checkbox column in the table (cards get ctx.toggle instead)
    // the list's own width: under cardsBelow, cards (it is measured once the rows are there, not the skeleton)
    const loaded = view !== undefined;
    useEffect(() => {
        const el = top.current;

        if (!el || cardsBelow === undefined) {
            return;
        }

        const watch = new ResizeObserver(([entry]) =>
            setNarrow(entry.contentRect.width < cardsBelow),
        );
        watch.observe(el);

        return () => watch.disconnect();
    }, [cardsBelow, loaded]);
    const cardsMode =
        renderCard !== undefined && (layout === 'cards' || mobile || narrow);
    // a table wider than its card scrolls sideways inside it; a soft fade on the side that has more says so
    const scroller = useRef<HTMLDivElement | null>(null);
    const [more, setMore] = useState({ left: false, right: false });
    useEffect(() => {
        const el = scroller.current;

        if (!el) {
            return;
        }

        const measure = () =>
            setMore((old) => {
                const next = {
                    left: el.scrollLeft > 2,
                    right: el.scrollLeft + el.clientWidth < el.scrollWidth - 2,
                };

                return old.left === next.left && old.right === next.right ? old : next;
            });
        const watch = new ResizeObserver(measure);

        watch.observe(el);

        if (el.firstElementChild) {
            watch.observe(el.firstElementChild);
        }

        el.addEventListener('scroll', measure, { passive: true });
        measure();

        return () => {
            watch.disconnect();
            el.removeEventListener('scroll', measure);
        };
    }, [loaded, cardsMode]);
    const picked = new Set(selection?.selected ?? []);
    const pick = (ids: string[], on: boolean) => {
        if (!selection) {
            return;
        }

        if (selection.all && !on) {
            // every row was picked: what's left is this page's other rows
            selection.onAll?.(false);
            const pageIds = (view?.data ?? []).map((row, i) =>
                getRowId ? getRowId(row, i) : String(i),
            );
            selection.onChange(pageIds.filter((id) => !ids.includes(id)));

            return;
        }

        const next = new Set(picked);

        for (const id of ids) {
            if (on) {
                next.add(id);
            } else {
                next.delete(id);
            }
        }

        selection.onChange([...next]);
    };
    const tableColumns: typeof columns =
        selection && !cardsMode
            ? [
                  {
                      id: '__select',
                      enableSorting: false,
                      meta: { className: 'w-10 min-w-10 max-w-10 pr-0' },
                      header: ({ table: t }) => {
                          const ids = t.getRowModel().rows.map((r) => r.id);
                          const on = ids.filter((id) => picked.has(id)).length;

                          return (
                              <Checkbox
                                  aria-label="Pick every row on this page"
                                  data-testid="datatable-select-page"
                                  checked={
                                      selection.all ||
                                      (on > 0 && on === ids.length)
                                          ? true
                                          : on > 0
                                            ? 'indeterminate'
                                            : false
                                  }
                                  onCheckedChange={(v) => pick(ids, v === true)}
                              />
                          );
                      },
                      cell: ({ row }) => (
                          <Checkbox
                              aria-label="Pick this row"
                              data-testid="datatable-select-row"
                              checked={selection.all || picked.has(row.id)}
                              onCheckedChange={(v) =>
                                  pick([row.id], v === true)
                              }
                          />
                      ),
                  },
                  ...columns,
              ]
            : columns;
    // freeze panes: which columns stay put on a sideways scroll
    const pinned = pinLeadingColumn && !cardsMode;
    const firstData = columns[0] ? columnId(columns[0]) : '';
    const pinClass = (id: string, head: boolean): string | undefined => {
        if (!pinned) {
            return undefined;
        }

        const bg = head
            ? 'bg-[color-mix(in_oklab,var(--muted)_40%,var(--card))]'
            : 'bg-card group-hover/row:bg-[color-mix(in_oklab,var(--muted)_50%,var(--card))] group-data-[state=selected]/row:bg-muted';

        if (id === '__select') {
            return cn('sticky left-0', head ? 'top-0 z-30' : 'z-10', bg);
        }

        if (id === firstData) {
            return cn(
                'sticky shadow-[inset_-1px_0_0_var(--border),6px_0_6px_-6px_rgb(0_0_0/0.15)]',
                selection ? 'left-10' : 'left-0',
                head ? 'top-0 z-30' : 'z-10',
                bg,
            );
        }

        return head ? cn('sticky top-0 z-20', bg) : undefined;
    };

    const table = useReactTable({
        data: view?.data ?? [],
        columns: tableColumns,
        getRowId,
        getCoreRowModel: getCoreRowModel(),
        manualSorting: true,
        manualPagination: true,
        enableMultiSort: false,
        defaultColumn: { enableSorting: false },
        state: { sorting },
        onSortingChange,
    });

    if (view === undefined) {
        return (
            <DataTableSkeleton
                columns={Math.min(columns.length, 6)}
                search={search}
            />
        );
    }

    const { meta, query } = view;
    const pageIds = table.getRowModel().rows.map((r) => r.id);
    const pagePicked =
        selection !== undefined &&
        (selection.all === true ||
            (pageIds.length > 0 && pageIds.every((id) => picked.has(id))));
    const searching = query.q !== '' || filtersActive;
    const cards = cardsMode;
    const sortOptions = columns
        .filter((c) => c.enableSorting)
        .map((c) => ({
            id: columnId(c),
            label:
                c.meta?.label ??
                (typeof c.header === 'string' ? c.header : columnId(c)),
        }));
    const currentSort: Sort = query.sort
        ? { id: query.sort, dir: query.dir }
        : null;

    const clear = () => {
        if (onClearFilters) {
            if (server) {
                onClearFilters({
                    [`${prefix}q`]: null,
                    [`${prefix}page`]: null,
                });
            } else {
                change({ q: '' });
                onClearFilters({});
            }

            return;
        }

        change({ q: '' });
    };

    const emptyState = searching ? (
        <div
            className="flex flex-col items-center gap-3 px-4 py-12 text-center text-muted-foreground"
            data-testid="datatable-no-results"
        >
            <SearchX className="size-8 opacity-60" />
            <div className="flex flex-col gap-1">
                <p className="font-medium text-foreground">No results</p>
                <p className="text-sm">
                    {query.q !== ''
                        ? `No ${noun[1]} match “${query.q}”${filtersActive ? ' with these filters' : ''}.`
                        : `No ${noun[1]} match these filters.`}
                </p>
            </div>
            <Button variant="outline" size="sm" onClick={clear}>
                <X className="size-4" />
                {query.q !== '' && !filtersActive
                    ? 'Clear search'
                    : 'Clear all'}
            </Button>
        </div>
    ) : (
        (empty ?? (
            <div
                className="flex flex-col items-center gap-3 px-4 py-12 text-center text-muted-foreground"
                data-testid="datatable-empty"
            >
                <Inbox className="size-8 opacity-60" />
                <p className="text-sm">No {noun[1]} yet.</p>
            </div>
        ))
    );

    const rowClick = (row: T) =>
        onRowClick
            ? (event: ReactMouseEvent<HTMLElement>) => {
                  if (activates(event)) {
                      onRowClick(row);
                  }
              }
            : undefined;

    return (
        <div
            ref={top}
            className={cn(
                '@container/datatable flex min-w-0 scroll-mt-4 flex-col gap-3',
                className,
            )}
            data-testid={testid ?? 'datatable'}
        >
            {(search ||
                toolbar ||
                actions ||
                (cards && sortOptions.length > 0)) && (
                <div className="flex flex-col gap-2 @xl/datatable:flex-row @xl/datatable:flex-wrap @xl/datatable:items-center">
                    {search && (
                        <DataTableSearch
                            applied={query.q}
                            onSearch={(q) => change({ q })}
                            placeholder={searchPlaceholder}
                        />
                    )}
                    {toolbar}
                    {((cards && sortOptions.length > 0) ||
                        actions ||
                        (cards && selection)) && (
                        <div className="flex flex-wrap items-center gap-2 @xl/datatable:ml-auto">
                            {cards && selection && meta.total > 0 && (
                                // cards have no header checkbox: the page's rows are picked here
                                <Button
                                    variant="outline"
                                    size="sm"
                                    className="h-9 gap-1.5"
                                    aria-pressed={pagePicked}
                                    onClick={() => pick(pageIds, !pagePicked)}
                                    data-testid="datatable-select-cards"
                                >
                                    {pagePicked ? <SquareCheck /> : <Square />}
                                    {pagePicked
                                        ? 'Unselect page'
                                        : 'Select page'}
                                </Button>
                            )}
                            {cards && sortOptions.length > 0 && (
                                <SortControl
                                    options={sortOptions}
                                    sort={currentSort}
                                    onSort={(sort) => change({ sort })}
                                    mobile={mobile}
                                />
                            )}
                            {actions}
                        </div>
                    )}
                </div>
            )}

            <div
                className={cn(
                    'transition-opacity',
                    (busy || stale) && 'opacity-60',
                    busy && 'pointer-events-none',
                )}
                aria-busy={busy || stale}
            >
                {meta.total === 0 ? (
                    <div className="rounded-xl border border-dashed">
                        {emptyState}
                    </div>
                ) : cards ? (
                    <ul
                        className={cn(
                            layout === 'cards'
                                ? (cardsClassName ??
                                      'grid grid-cols-1 gap-3 @xl/datatable:grid-cols-2 @5xl/datatable:grid-cols-3')
                                : 'flex flex-col gap-2',
                        )}
                        data-testid="datatable-cards"
                    >
                        {table.getRowModel().rows.map((row) => (
                            <li
                                key={row.id}
                                className={cn(
                                    'min-w-0',
                                    onRowClick && 'cursor-pointer',
                                    rowClassName?.(row.original),
                                )}
                                onClick={rowClick(row.original)}
                            >
                                {renderCard(row.original, {
                                    selectable: selection !== undefined,
                                    selected:
                                        selection !== undefined &&
                                        (selection.all === true ||
                                            picked.has(row.id)),
                                    toggle: () =>
                                        pick(
                                            [row.id],
                                            !(
                                                selection?.all === true ||
                                                picked.has(row.id)
                                            ),
                                        ),
                                })}
                            </li>
                        ))}
                    </ul>
                ) : (
                    <div className="relative overflow-clip rounded-xl border bg-card" data-test="table-frame">
                        <div
                            aria-hidden
                            data-test="fade-left"
                            className={cn(
                                'pointer-events-none absolute inset-y-0 left-0 z-20 w-8 bg-gradient-to-r from-card to-transparent transition-opacity',
                                more.left ? 'opacity-100' : 'opacity-0',
                            )}
                        />
                        <div
                            aria-hidden
                            data-test="fade-right"
                            className={cn(
                                'pointer-events-none absolute inset-y-0 right-0 z-20 w-10 bg-gradient-to-l from-card to-transparent transition-opacity',
                                more.right ? 'opacity-100' : 'opacity-0',
                            )}
                        />
                        <Table
                            containerRef={scroller}
                            containerClassName={cn(
                                pinned &&
                                    'scroll-thin max-h-[calc(100svh-14rem)] min-h-64 overflow-auto overscroll-x-contain',
                            )}
                        >
                            <TableHeader className="bg-muted/40">
                                {table.getHeaderGroups().map((group) => (
                                    <TableRow
                                        key={group.id}
                                        className="hover:bg-transparent"
                                    >
                                        {group.headers.map((header) => (
                                            <TableHead
                                                key={header.id}
                                                className={cn(
                                                    header.column.columnDef.meta
                                                        ?.headerClassName ??
                                                        header.column.columnDef
                                                            .meta?.className,
                                                    'align-middle',
                                                    pinClass(
                                                        header.column.id,
                                                        true,
                                                    ),
                                                )}
                                                aria-sort={
                                                    header.column.getIsSorted() ===
                                                    'asc'
                                                        ? 'ascending'
                                                        : header.column.getIsSorted() ===
                                                            'desc'
                                                          ? 'descending'
                                                          : undefined
                                                }
                                            >
                                                <DataTableColumnHeader
                                                    header={header}
                                                />
                                            </TableHead>
                                        ))}
                                    </TableRow>
                                ))}
                            </TableHeader>
                            <TableBody>
                                {table.getRowModel().rows.map((row) => (
                                    <TableRow
                                        key={row.id}
                                        data-testid="datatable-row"
                                        data-state={
                                            selection &&
                                            (selection.all ||
                                                picked.has(row.id))
                                                ? 'selected'
                                                : undefined
                                        }
                                        className={cn(
                                            'group/row',
                                            onRowClick && 'cursor-pointer',
                                            rowClassName?.(row.original),
                                        )}
                                        onClick={rowClick(row.original)}
                                    >
                                        {row.getVisibleCells().map((cell) => (
                                            <TableCell
                                                key={cell.id}
                                                className={cn(
                                                    cell.column.columnDef.meta
                                                        ?.className,
                                                    pinClass(
                                                        cell.column.id,
                                                        false,
                                                    ),
                                                )}
                                            >
                                                {flexRender(
                                                    cell.column.columnDef.cell,
                                                    cell.getContext(),
                                                )}
                                            </TableCell>
                                        ))}
                                    </TableRow>
                                ))}
                            </TableBody>
                        </Table>
                    </div>
                )}
            </div>

            {footer}

            {selection &&
                meta.total > 0 &&
                (selection.all || selection.selected.length > 0) && (
                    <SelectionBar
                        selection={selection}
                        total={meta.total}
                        pageCount={
                            meta.to !== null && meta.from !== null
                                ? meta.to - meta.from + 1
                                : 0
                        }
                        noun={noun}
                        onClear={() => {
                            selection.onAll?.(false);
                            selection.onChange([]);
                        }}
                    />
                )}

            {meta.total > 0 && (
                <DataTableFooter
                    showing={
                        <>
                            Showing{' '}
                            {meta.from === meta.to
                                ? count(meta.from ?? 0)
                                : `${count(meta.from ?? 0)}–${count(meta.to ?? 0)}`}{' '}
                            of {count(meta.total)}{' '}
                            {meta.total === 1 ? noun[0] : noun[1]}
                        </>
                    }
                    busy={busy}
                    page={meta.page}
                    lastPage={meta.lastPage}
                    perPage={meta.perPage}
                    perPageLabel={cards ? 'Per page' : 'Rows per page'}
                    onPage={(page) => change({ page })}
                    onPerPage={(perPage) => change({ perPage })}
                />
            )}
        </div>
    );
}
