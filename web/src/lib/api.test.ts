import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api, ApiError, plain } from '@/lib/api';
import { markSignedIn, nav, onSessionEnded, resetSession } from '@/lib/session';

const reply = (status: number, body: unknown) =>
    Promise.resolve(new Response(typeof body === 'string' ? body : JSON.stringify(body), { status }));

describe('api', () => {
    beforeEach(() => {
        resetSession();
        vi.spyOn(nav, 'assign').mockImplementation(() => undefined);
    });

    afterEach(() => vi.restoreAllMocks());

    it('posts Connect JSON to the service method with the CSRF header and same-origin cookies', async () => {
        const fetchMock = vi.spyOn(globalThis, 'fetch').mockImplementation(() => reply(200, { jobs: [] }));

        const out = await api<{ jobs: unknown[] }>('Jobs/List', { page: { size: 25 } });

        expect(out).toEqual({ jobs: [] });
        const [url, init] = fetchMock.mock.calls[0];
        expect(url).toBe('/radiance.flow.v1.Jobs/List');
        expect(init?.method).toBe('POST');
        expect(init?.credentials).toBe('same-origin');
        expect(new Headers(init?.headers).get('X-Flow-CSRF')).toBe('1');
        expect(new Headers(init?.headers).get('Content-Type')).toBe('application/json');
        expect(JSON.parse(String(init?.body))).toEqual({ page: { size: 25 } });
    });

    it('sends {} for an empty message and accepts an empty answer', async () => {
        const fetchMock = vi.spyOn(globalThis, 'fetch').mockImplementation(() => reply(200, ''));

        expect(await api('Monitor/Overview')).toEqual({});
        expect(String(fetchMock.mock.calls[0][1]?.body)).toBe('{}');
    });

    it('turns {code, message} into an ApiError', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => reply(404, { code: 'not_found', message: 'no such job' }));

        await expect(api('Jobs/Get', { id: 'x' })).rejects.toMatchObject({ code: 'not_found', message: 'no such job' });
    });

    it('goes to /auth/signin on unauthenticated before we know who you are', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => reply(401, { code: 'unauthenticated', message: '' }));

        await expect(api('Jobs/List')).rejects.toBeInstanceOf(ApiError);
        expect(nav.assign).toHaveBeenCalledWith('/auth/signin');
    });

    it('says the session ended (no redirect) when it ends mid-session', async () => {
        markSignedIn();
        const ended = vi.fn();
        onSessionEnded(ended);
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => reply(401, { code: 'unauthenticated', message: '' }));

        await expect(api('Jobs/List')).rejects.toMatchObject({ code: 'unauthenticated' });
        expect(ended).toHaveBeenCalledTimes(1);
        expect(nav.assign).not.toHaveBeenCalled();
    });

    it('reads permission_denied (and a bare 403) as the permission state', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => reply(403, { code: 'permission_denied', message: 'owner only' }));
        const e = await api('Jobs/Retry', { id: 'x' }).catch((err: unknown) => err);

        expect(e).toBeInstanceOf(ApiError);
        expect((e as ApiError).denied).toBe(true);
        expect(plain(e)).toBe('Only the owner can do this.');

        vi.spyOn(globalThis, 'fetch').mockImplementation(() => reply(403, 'nope'));
        expect(((await api('Jobs/Retry').catch((err: unknown) => err)) as ApiError).code).toBe('permission_denied');
    });

    it('treats no answer and 5xx as unreachable', async () => {
        vi.spyOn(globalThis, 'fetch').mockImplementation(() => Promise.reject(new TypeError('failed')));
        const down = (await api('Jobs/List').catch((err: unknown) => err)) as ApiError;

        expect(down.offline).toBe(true);
        expect(plain(down)).toBe('Flow can’t be reached right now.');

        vi.spyOn(globalThis, 'fetch').mockImplementation(() => reply(502, '<html>bad gateway</html>'));
        expect(((await api('Jobs/List').catch((err: unknown) => err)) as ApiError).offline).toBe(true);
    });

    it('drops the "Flow code: " lead from a message', () => {
        expect(plain(new ApiError('invalid_argument', 'Flow invalid_argument: name is empty'))).toBe('name is empty');
    });
});
