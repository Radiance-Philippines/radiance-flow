import { describe, expect, it, vi } from 'vitest';
import { listQuery, paginateRows } from '@/lib/listquery';
import { createPager } from '@/lib/pager';

/** A fake Flow with 7 rows, 3 per page, cursors "c1", "c2" */
function fakeFlow(counted: boolean) {
    const rows = Array.from({ length: 7 }, (_, i) => ({ id: `r${i + 1}` }));

    return vi.fn((_method: string, body: Record<string, unknown>) => {
        const page = body.page as { size: number; after?: string };
        const start = page.after ? Number(page.after.slice(1)) : 0;
        const slice = rows.slice(start, start + page.size);
        const end = start + page.size;

        return Promise.resolve({
            jobs: slice,
            page: { next: end < rows.length ? `c${end}` : '', ...(counted ? { total: String(rows.length) } : {}) },
        });
    });
}

const list = (page: number) => listQuery(new URLSearchParams({ page: String(page), per_page: '10' }), { perPage: 10 });

describe('pager', () => {
    const three = (page: number) => ({ ...list(page), perPage: 3 });

    it('walks the cursors to the page asked for, then remembers them', async () => {
        const call = fakeFlow(false);
        const pager = createPager(call as never);

        const p3 = await pager.page<{ id: string }>(three(3), 'Jobs/List', {}, 'jobs');

        expect(p3.data.map((r) => r.id)).toEqual(['r7']);
        expect(call).toHaveBeenCalledTimes(3);
        expect(p3.meta).toMatchObject({ page: 3, lastPage: 3, total: 7, from: 7, to: 7 });

        // page 2 now starts from the remembered cursor: one call
        const p2 = await pager.page<{ id: string }>(three(2), 'Jobs/List', {}, 'jobs');

        expect(p2.data.map((r) => r.id)).toEqual(['r4', 'r5', 'r6']);
        expect(call).toHaveBeenCalledTimes(4);
        expect(call.mock.calls[3][1]).toMatchObject({ page: { size: 3, after: 'c3' } });
    });

    it('without a count, the last page is the one after the current while a next cursor exists', async () => {
        const pager = createPager(fakeFlow(false) as never);
        const p1 = await pager.page(three(1), 'Jobs/List', {}, 'jobs');

        expect(p1.meta.lastPage).toBe(2); // 1 * 3 + 1 = 4 → two pages "so far"
        expect(p1.meta.total).toBe(4);
    });

    it('uses the count when Flow gives one', async () => {
        const pager = createPager(fakeFlow(true) as never);
        const p1 = await pager.page(three(1), 'Jobs/List', {}, 'jobs');

        expect(p1.meta).toMatchObject({ total: 7, lastPage: 3, from: 1, to: 3 });
    });

    it('a page past the end shows the last page', async () => {
        const pager = createPager(fakeFlow(true) as never);
        const p = await pager.page<{ id: string }>(three(9), 'Jobs/List', {}, 'jobs');

        expect(p.meta.page).toBe(3);
        expect(p.data.map((r) => r.id)).toEqual(['r7']);
    });

    it('forgets cursors after ten minutes and keeps lists with different bodies apart', async () => {
        let now = 0;
        const call = fakeFlow(false);
        const pager = createPager(call as never, () => now);

        await pager.page(three(2), 'Jobs/List', {}, 'jobs');
        await pager.page(three(2), 'Jobs/List', { search: 'x' }, 'jobs');
        expect(call).toHaveBeenCalledTimes(4);

        now = 11 * 60 * 1000;
        await pager.page(three(2), 'Jobs/List', {}, 'jobs');
        expect(call).toHaveBeenCalledTimes(6);
    });

    it('maps rows', async () => {
        const pager = createPager(fakeFlow(true) as never);
        const p = await pager.page<{ id: string }>(three(1), 'Jobs/List', {}, 'jobs', (r) => ({ id: r.id.toUpperCase() }));

        expect(p.data[0].id).toBe('R1');
    });
});

describe('listQuery', () => {
    it('reads the page, size, sort and search, with a prefix', () => {
        const q = listQuery(new URLSearchParams('hooks_page=2&hooks_per_page=60&hooks_sort=name&hooks_dir=desc&hooks_q=%20amlo '), {
            prefix: 'hooks_',
            sorts: { name: 'name' },
        });

        expect(q).toMatchObject({ page: 2, perPage: 50, sort: 'name', dir: 'desc', search: 'amlo' });
    });

    it('ignores an unknown sort and junk numbers', () => {
        const q = listQuery(new URLSearchParams('page=-4&per_page=abc&sort=drop&dir=desc'), { sorts: { name: 'name' } });

        expect(q).toMatchObject({ page: 1, perPage: 25, sort: null, dir: 'asc' });
    });

    it('pages, sorts and searches rows itself', () => {
        const rows = [
            { app: 'b', lines: 10 },
            { app: 'a', lines: 9 },
            { app: 'c', lines: 100 },
        ];
        const q = listQuery(new URLSearchParams('sort=lines&dir=desc&per_page=10'), { sorts: { lines: 'lines', app: 'app' } });

        expect(paginateRows(q, rows, ['app']).data.map((r) => r.app)).toEqual(['c', 'b', 'a']);
        const found = paginateRows(listQuery(new URLSearchParams('q=b')), rows, ['app']);

        expect(found.meta.total).toBe(1);
    });
});
