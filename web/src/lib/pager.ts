/*
 * Flow pages its lists with a cursor (`page.after`, PageInfo.next); the DataTable has page numbers. This walks the
 * cursors for the page asked for, remembering each one for ten minutes in the browser so the next page is one call,
 * and gives the same {data, meta, query} as the admin's Pager did. When Flow doesn't count (total -1) the last page
 * is the one after the current page while a next cursor exists.
 */
import type { Paged } from '@/components/data-table';
import { api, type Method } from '@/lib/api';
import { applied, pageMeta, type ListQuery } from '@/lib/listquery';

const REMEMBER_MS = 10 * 60 * 1000;

type Call = (method: Method, body: Record<string, unknown>) => Promise<Record<string, unknown>>;

type PageInfo = { next?: string; total?: string | number };

export type Pager = {
    page: <T>(
        list: ListQuery,
        method: Method,
        body: Record<string, unknown>,
        items: string,
        map?: (row: T) => T,
    ) => Promise<Paged<T>>;
    forget: () => void;
};

/** `call` and `now` are injectable for tests */
export function createPager(call: Call = api as Call, now: () => number = Date.now): Pager {
    const memory = new Map<string, { at: number; cursors: Record<number, string> }>();

    return {
        forget: () => memory.clear(),

        async page<T>(
            list: ListQuery,
            method: Method,
            body: Record<string, unknown>,
            items: string,
            map?: (row: T) => T,
        ): Promise<Paged<T>> {
            const size = list.perPage;
            const want = list.page;
            const key = `${method}|${JSON.stringify(body)}|${size}`;
            const kept = memory.get(key);
            const cursors: Record<number, string> =
                kept && now() - kept.at < REMEMBER_MS ? { ...kept.cursors } : { 1: '' };
            let page = Math.max(
                1,
                ...Object.keys(cursors)
                    .map(Number)
                    .filter((p) => p <= want),
            );
            let answer: Record<string, unknown>;
            let next = '';

            for (;;) {
                const window: Record<string, unknown> = { size };

                if ((cursors[page] ?? '') !== '') {
                    window.after = cursors[page];
                }

                answer = await call(method, { ...body, page: window });
                next = String((answer.page as PageInfo | undefined)?.next ?? '');

                if (next !== '') {
                    cursors[page + 1] = next;
                }

                if (page >= want || next === '') {
                    break;
                }

                page++;
            }

            memory.set(key, { at: now(), cursors });

            const rows = ((answer[items] as T[] | undefined) ?? []).slice();
            const data = map ? rows.map(map) : rows;
            const counted = Number((answer.page as PageInfo | undefined)?.total ?? -1);
            const total =
                counted >= 0
                    ? counted
                    : next === ''
                      ? (page - 1) * size + data.length
                      : page * size + 1;

            return { data, meta: pageMeta(list, data.length, page, total), query: applied(list) };
        },
    };
}

/** The app's pager (its cursor memory lives as long as the tab) */
export const pager = createPager();
