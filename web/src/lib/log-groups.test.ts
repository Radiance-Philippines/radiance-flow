import { describe, expect, it } from 'vitest';
import { parseGroups } from '@/lib/log-groups';

describe('parseGroups', () => {
    it('reads several groups and the lines between them, in order', () => {
        const log =
            'hello\n::group::Install\nnpm ci\n::endgroup::\nmiddle\n::group::Build\nvite build\n::endgroup::\n';
        const parts = parseGroups(log);

        expect(parts.map((p) => p.type)).toEqual(['text', 'group', 'text', 'group']);
        expect(parts[0]).toEqual({ type: 'text', text: 'hello' });
        expect(parts[1]).toMatchObject({ name: 'Install', body: 'npm ci', closed: true });
        expect(parts[3]).toMatchObject({ name: 'Build', closed: true });
    });

    it('a group still open is not closed (a live tail, or a job that died in it)', () => {
        const parts = parseGroups('::group::Test\nrunning 3 tests\ntest a ok\n');

        expect(parts).toHaveLength(1);
        expect(parts[0]).toMatchObject({ name: 'Test', closed: false, body: 'running 3 tests\ntest a ok' });
    });

    it('a group arriving line by line grows, then closes', () => {
        const live = (n: number) =>
            parseGroups(['::group::Build', 'a', 'b', '::endgroup::'].slice(0, n).join('\n'));

        expect(live(2)).toMatchObject([{ closed: false, body: 'a' }]);
        expect(live(3)).toMatchObject([{ closed: false, body: 'a\nb' }]);
        expect(live(4)).toMatchObject([{ closed: true, body: 'a\nb' }]);
    });

    it('takes the duration from the last line and hides that line', () => {
        const g = (t: string) => parseGroups(t)[0] as { body: string; duration: string | null };

        expect(g('::group::A\nx\n› done in 12.5 s\n::endgroup::')).toMatchObject({ body: 'x', duration: '12.5 s' });
        expect(g('::group::A\nx\n› done in 340ms\n::endgroup::')).toMatchObject({ duration: '340 ms' });
        expect(g('::group::A\nx\n› done in 2 min\n::endgroup::')).toMatchObject({ duration: '2 min' });
        // not the last line, or not that shape: nothing is taken, nothing hidden
        expect(g('::group::A\n› done in 3 s\nmore\n::endgroup::')).toMatchObject({ duration: null });
        expect(g('::group::A\nx\n› finished in 3 s\n::endgroup::')).toMatchObject({
            duration: null,
            body: 'x\n› finished in 3 s',
        });
    });

    it('drops an endgroup whose opener the tail cut off', () => {
        expect(parseGroups('tail\n::endgroup::\nmore\n')).toEqual([{ type: 'text', text: 'tail\nmore' }]);
    });
});
