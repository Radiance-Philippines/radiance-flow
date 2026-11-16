/*
 * One list's page, page size, sort and search, read from the URL (the admin's ListQuery, ported):
 *
 *   ?page=2&per_page=25&sort=name&dir=desc&q=amlo
 *
 * A screen with two lists gives the second a prefix (`hooks_page=2`), so their URLs never mix.
 */
import type { PageMeta, Paged } from '@/components/data-table';

export const PER_PAGE = [10, 25, 50, 100] as const;
const MAX_SEARCH = 100;
const MAX_WORDS = 8;

export type ListQuery = {
    page: number;
    perPage: number;
    sort: string | null;
    dir: 'asc' | 'desc';
    search: string;
    prefix: string;
    /** the columns this list may sort by (client-side lists only) */
    sorts: Record<string, string | string[]>;
};

export type ListOptions = {
    sorts?: Record<string, string | string[]>;
    sort?: string | null;
    dir?: 'asc' | 'desc';
    perPage?: number;
    prefix?: string;
};

const intOf = (raw: string | null): number | null => {
    if (raw === null || !/^-?\d+$/.test(raw.trim())) {
        return null;
    }

    return Number.parseInt(raw, 10);
};

export function listQuery(params: URLSearchParams, o: ListOptions = {}): ListQuery {
    const prefix = o.prefix ?? '';
    const sorts = o.sorts ?? {};
    const fallback = o.perPage ?? 25;
    const asked = params.get(`${prefix}sort`);
    const askedSort = asked !== null && asked in sorts ? asked : null;

    const page = intOf(params.get(`${prefix}page`));
    const size = intOf(params.get(`${prefix}per_page`));
    // the asked size if it's on offer; between two, the one below; too big, the biggest
    const fits = size === null ? [] : PER_PAGE.filter((s) => s <= size);
    const perPage =
        size === null || size < 1
            ? fallback
            : fits.length === 0
              ? PER_PAGE[0]
              : Math.max(...fits);

    return {
        page: page !== null && page >= 1 ? Math.min(page, 1_000_000) : 1,
        perPage,
        sort: askedSort ?? o.sort ?? null,
        dir:
            askedSort !== null
                ? params.get(`${prefix}dir`) === 'desc'
                    ? 'desc'
                    : 'asc'
                : o.dir === 'desc'
                  ? 'desc'
                  : 'asc',
        search: (params.get(`${prefix}q`) ?? '').trim().slice(0, MAX_SEARCH).trim(),
        prefix,
        sorts,
    };
}

export function applied(list: ListQuery) {
    return {
        q: list.search,
        sort: list.sort,
        dir: list.dir,
        perPage: list.perPage,
        prefix: list.prefix,
    };
}

export const words = (list: ListQuery): string[] =>
    list.search.split(/\s+/).filter(Boolean).slice(0, MAX_WORDS);

/** The page meta for a page of rows */
export function pageMeta(list: ListQuery, rows: number, page: number, total: number): PageMeta {
    const from = rows === 0 ? null : (page - 1) * list.perPage + 1;

    return {
        page,
        lastPage: Math.max(1, Math.ceil(total / list.perPage)),
        perPage: list.perPage,
        total,
        from,
        to: from === null ? null : from + rows - 1,
    };
}

const text = (value: unknown): string => {
    if (typeof value === 'string') return value;
    if (typeof value === 'number') return String(value);
    if (typeof value === 'boolean') return value ? 'yes' : 'no';
    if (Array.isArray(value)) return value.map(text).join(' ');

    return '';
};

const dataGet = (row: Record<string, unknown>, key: string): unknown =>
    key.split('.').reduce<unknown>(
        (acc, part) =>
            acc !== null && typeof acc === 'object'
                ? (acc as Record<string, unknown>)[part]
                : undefined,
        row,
    );

const blank = (v: unknown): boolean => v === null || v === undefined || v === '';

const numeric = (v: unknown): boolean =>
    typeof v === 'number' || (typeof v === 'string' && v.trim() !== '' && Number.isFinite(Number(v)));

/** Two sort values: empty last either way, numbers as numbers, words without case */
export function compare(a: unknown, b: unknown, sign: 1 | -1): number {
    if (Array.isArray(a) && Array.isArray(b)) {
        for (let i = 0; i < a.length; i++) {
            const order = compare(a[i], b[i], sign);

            if (order !== 0) return order;
        }

        return 0;
    }

    const blankA = blank(a);
    const blankB = blank(b);

    if (blankA || blankB) {
        return blankA === blankB ? 0 : blankA ? 1 : -1;
    }

    const order =
        numeric(a) && numeric(b)
            ? Math.sign(Number(a) - Number(b))
            : text(a).localeCompare(text(b), 'en', { numeric: true, sensitivity: 'base' });

    return order * sign;
}

/** One page of rows that don't come paged from Flow: searched in the given keys, sorted, paged. */
export function paginateRows<T extends Record<string, unknown>>(
    list: ListQuery,
    rows: T[],
    searchKeys: string[],
): Paged<T> {
    let all = rows;
    const ws = words(list);

    if (ws.length > 0) {
        all = all.filter((row) => {
            const hay = searchKeys.map((k) => text(dataGet(row, k))).join(' ').toLowerCase();

            return ws.every((w) => hay.includes(w.toLowerCase()));
        });
    }

    if (list.sort !== null && list.sort in list.sorts) {
        const how = list.sorts[list.sort];
        const value = (row: T): unknown =>
            Array.isArray(how) ? how.map((k) => dataGet(row, k)) : dataGet(row, how);
        const sign = list.dir === 'desc' ? -1 : 1;

        // a stable sort: rows that compare equal keep the list's own order
        all = all
            .map((row, i) => ({ row, i, v: value(row) }))
            .sort((a, b) => compare(a.v, b.v, sign) || a.i - b.i)
            .map((e) => e.row);
    }

    const total = all.length;
    const lastPage = Math.max(1, Math.ceil(total / list.perPage));
    const page = Math.min(list.page, lastPage);
    const data = all.slice((page - 1) * list.perPage, page * list.perPage);

    return { data, meta: pageMeta(list, data.length, page, total), query: applied(list) };
}
