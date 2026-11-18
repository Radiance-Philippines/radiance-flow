import { describe, expect, it } from 'vitest';
import { occurrences, parseCron } from '@/lib/cron';

// 2026-11-18 10:00:00 Manila = 02:00:00 UTC
const T0 = Date.UTC(2026, 10, 18, 2, 0, 0);
const MIN = 60_000;
const run = (expr: string, from: number, to: number, zone = 'Asia/Manila') => {
    const c = parseCron(expr);

    expect(c).not.toBeNull();

    return occurrences(c!, zone, from, to);
};

describe('cron in the browser', () => {
    it('every minute and every five minutes', () => {
        expect(run('* * * * *', T0, T0 + 5 * MIN)).toHaveLength(5);
        expect(run('*/5 * * * *', T0, T0 + 30 * MIN)).toEqual([5, 10, 15, 20, 25, 30].map((m) => T0 + m * MIN));
    });

    it('is strictly after `from`', () => {
        expect(run('0 * * * *', T0, T0 + 59 * MIN)).toEqual([]);
        expect(run('0 * * * *', T0 - 1, T0 + 59 * MIN)).toEqual([T0]);
    });

    it('reads @hourly and a daily time in the schedule zone', () => {
        expect(run('@hourly', T0, T0 + 3 * 3600_000)).toHaveLength(3);
        // 2:00 AM Manila = 18:00 UTC the day before
        expect(run('0 2 * * *', T0, T0 + 24 * 3600_000, 'Asia/Manila')).toEqual([Date.UTC(2026, 10, 18, 18, 0, 0)]);
        expect(run('0 2 * * *', T0, T0 + 24 * 3600_000, 'UTC')).toEqual([Date.UTC(2026, 10, 19, 2, 0, 0)]);
    });

    it('reads lists, ranges, names and the 6-field form', () => {
        expect(run('0,30 10 * * *', T0 - MIN, T0 + 3600_000)).toEqual([T0, T0 + 30 * MIN]);
        // Wednesday 10:00 and 11:00 Manila
        expect(run('0 10-11 * * mon-fri', T0 - MIN, T0 + 3 * 3600_000)).toHaveLength(2);
        expect(run('*/20 * * * * *', T0, T0 + MIN)).toHaveLength(3);
        // 7 is Sunday: 22 Nov 2026
        expect(run('0 10 * * 7', T0, T0 + 5 * 86_400_000)).toEqual([T0 + 4 * 86_400_000]);
    });

    it('either day-of-month or weekday when both are given', () => {
        // Wed 18 Nov 2026: day 18 or Sunday → Wednesday matches by the day
        expect(run('0 10 18 * 0', T0 - MIN, T0 + MIN)).toEqual([T0]);
        expect(run('0 10 19 * 0', T0 - MIN, T0 + MIN)).toEqual([]);
    });

    it('says null for what it does not read', () => {
        for (const bad of ['0 0 L * *', '0 0 * * 5#2', 'nope', '* * * *', '61 * * * *', '*/0 * * * *']) {
            expect(parseCron(bad)).toBeNull();
        }
    });

    it('caps the count', () => {
        expect(occurrences(parseCron('* * * * *')!, 'UTC', T0, T0 + 1e9, 10)).toHaveLength(10);
    });
});
