import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { getConnection, reportDown, reportOk, resetConnection } from '@/lib/connection';
import { markSignedIn, nav, onSessionEnded, ping, resetSession } from '@/lib/session';

describe('connection', () => {
    beforeEach(() => {
        resetConnection();
        resetSession();
        vi.spyOn(nav, 'assign').mockImplementation(() => undefined);
    });

    afterEach(() => vi.restoreAllMocks());

    it('is down after a failure and back after an answer, remembering when it last answered', () => {
        reportOk(1000);
        reportDown(2000);
        expect(getConnection()).toEqual({ down: true, since: 2000, lastOk: 1000 });

        reportOk(3000);
        expect(getConnection()).toEqual({ down: false, since: null, lastOk: 3000 });
    });

    it('ping: a dropped connection or a 5xx is down, an answer is up', async () => {
        vi.spyOn(globalThis, 'fetch').mockRejectedValueOnce(new TypeError('x'));
        await ping();
        expect(getConnection().down).toBe(true);

        vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(new Response('{}', { status: 200 }));
        await ping();
        expect(getConnection().down).toBe(false);

        vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(new Response('x', { status: 502 }));
        await ping();
        expect(getConnection().down).toBe(true);
    });

    it('ping: a 401 mid-session ends the session (not "down")', async () => {
        markSignedIn();
        const ended = vi.fn();

        onSessionEnded(ended);
        vi.spyOn(globalThis, 'fetch').mockResolvedValueOnce(new Response('{}', { status: 401 }));
        await ping();
        expect(ended).toHaveBeenCalled();
        expect(getConnection().down).toBe(false);
    });
});
