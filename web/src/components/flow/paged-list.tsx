import type { ColumnDef } from '@tanstack/react-table';
import type { ReactNode } from 'react';
import { DataTable } from '@/components/data-table';

/**
 * A short list inside a page (a repository's pipelines, runs and pull requests, a pull request's new findings): ten at
 * a time with the page controls under it, since every list paginates. The rows are always cards, so a row can hold its
 * own buttons and panels. `prefix` keeps two lists on one screen apart in the address (`?runs_page=2`).
 */
export function PagedList<T>({
    rows,
    prefix,
    noun,
    getRowId,
    renderCard,
    perPage = 10,
}: {
    rows: T[];
    prefix: string;
    noun: [string, string];
    getRowId: (row: T) => string;
    renderCard: (row: T) => ReactNode;
    perPage?: 10 | 25;
}) {
    // one column keeps the table's own machinery happy; the rows are never drawn as a table
    const columns: ColumnDef<T>[] = [{ id: 'row', header: noun[1] }];

    return (
        <DataTable
            rows={rows}
            columns={columns}
            getRowId={getRowId}
            prefix={prefix}
            search={false}
            perPage={perPage}
            noun={noun}
            layout="cards"
            cardsClassName="flex flex-col gap-2"
            renderCard={renderCard}
            testid={`list-${prefix}`}
        />
    );
}
