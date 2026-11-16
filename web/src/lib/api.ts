/*
 * The one client to Flow: Connect over JSON on the same origin (radiance-flow/docs/PROTOCOL.md §1).
 *
 *   api("Jobs/List", { page: { size: 25 } })
 *     → POST /radiance.flow.v1.Jobs/List   Content-Type: application/json, X-Flow-CSRF: 1, same-origin cookies
 *
 * proto3 JSON: lowerCamelCase, int64 as strings, bytes as base64, enums by name. An error answer is {code, message}.
 */
import { reportDown, reportOk } from '@/lib/connection';
import { handleUnauthenticated } from '@/lib/session';

/** "Jobs/List" → the Service/Method Flow knows */
export type Method = `${string}/${string}`;

export class ApiError extends Error {
    constructor(
        public readonly code: string,
        message: string,
        public readonly status = 0,
    ) {
        super(message);
        this.name = 'ApiError';
    }

    get offline(): boolean {
        return this.code === 'unavailable';
    }

    get denied(): boolean {
        return this.code === 'permission_denied';
    }
}

export const PACKAGE = 'radiance.flow.v1';

/** The answer to show for a refusal, without the "Flow invalid_argument: " lead some messages carry */
export function plain(error: unknown): string {
    if (error instanceof ApiError) {
        if (error.offline) {
            return 'Flow can’t be reached right now.';
        }

        if (error.denied) {
            return 'Only the owner can do this.';
        }

        const message = error.message.replace(/^Flow [a-z_]+: /, '');

        return message !== '' ? message : 'Flow refused this.';
    }

    return error instanceof Error ? error.message : 'Something went wrong.';
}

export async function api<T = Record<string, unknown>>(
    method: Method,
    body: Record<string, unknown> = {},
    init: { signal?: AbortSignal } = {},
): Promise<T> {
    let response: Response;

    try {
        response = await fetch(`/${PACKAGE}.${method}`, {
            method: 'POST',
            credentials: 'same-origin',
            headers: {
                'Content-Type': 'application/json',
                'X-Flow-CSRF': '1',
                'Connect-Protocol-Version': '1',
                Accept: 'application/json',
            },
            body: JSON.stringify(body),
            signal: init.signal,
        });
    } catch (e) {
        if (e instanceof DOMException && e.name === 'AbortError') {
            throw e;
        }

        reportDown();

        throw new ApiError('unavailable', 'Flow can’t be reached.');
    }

    if (response.ok) {
        reportOk();
        const text = await response.text();

        return (text === '' ? {} : JSON.parse(text)) as T;
    }

    const failure = (await response.json().catch(() => null)) as {
        code?: string;
        message?: string;
    } | null;
    const code =
        typeof failure?.code === 'string' && failure.code !== ''
            ? failure.code
            : response.status === 401
              ? 'unauthenticated'
              : response.status === 403
                ? 'permission_denied'
                : response.status >= 500
                  ? 'unavailable'
                  : 'internal';

    if (code === 'unavailable') {
        reportDown();
    } else {
        // Flow answered, even if it said no
        reportOk();
    }

    if (code === 'unauthenticated') {
        handleUnauthenticated();
    }

    throw new ApiError(code, failure?.message ?? `HTTP ${response.status}`, response.status);
}
