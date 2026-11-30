/*
 * Who is signed in, and what happens when the session ends. There is no sign-in form here: `/auth/signin` is a
 * server route that sends people to Radiance ID (OIDC, authorization code + PKCE); `/auth/callback` starts the
 * session cookie. The signed-out screen has the "Sign in with Radiance ID" button.
 */

import { reportDown, reportOk } from '@/lib/connection';

export type Role = 'owner' | 'staff';

export type Me = { name: string; role: Role; expires?: string | number };

export const SIGN_IN_PATH = '/auth/signin';

export const signInUrl = (): string => SIGN_IN_PATH;

/** Where the page goes when a sign-in is needed (replaceable in tests) */
export const nav = {
    assign: (url: string): void => window.location.assign(url),
};

let signedIn = false;
let ended = false;
const listeners = new Set<() => void>();

/** Called once `/auth/me` answered: from now on a 401 means "your session ended", not "go sign in" */
export function markSignedIn(): void {
    signedIn = true;
    ended = false;
}

export function resetSession(): void {
    signedIn = false;
    ended = false;
    listeners.clear();
}

/** Run `cb` when a signed-in session ends (an answer of 401 mid-session). It also runs now if that already happened. */
export function onSessionEnded(cb: () => void): () => void {
    listeners.add(cb);

    if (ended) {
        cb();
    }

    return () => {
        listeners.delete(cb);
    };
}

/** A 401 from Flow: before we knew who you are → sign in; after → the calm "session ended" state */
export function handleUnauthenticated(): void {
    if (!signedIn) {
        nav.assign(SIGN_IN_PATH);

        return;
    }

    ended = true;
    listeners.forEach((cb) => cb());
}

/** GET /auth/me. null = not signed in (401). Throws when Flow can't be reached. */
export async function fetchMe(): Promise<Me | null> {
    const response = await fetch('/auth/me', {
        credentials: 'same-origin',
        headers: { Accept: 'application/json' },
    });

    if (response.status === 401) {
        return null;
    }

    if (!response.ok) {
        throw new Error(`HTTP ${response.status}`);
    }

    const me = (await response.json()) as Me;

    return { ...me, role: me.role === 'owner' ? 'owner' : 'staff' };
}

/**
 * A quiet check that Flow still answers and still knows you (every 10 s while the app is open), so a page that
 * doesn't poll learns too when Flow drops or the session ends.
 */
export async function ping(): Promise<void> {
    try {
        const response = await fetch('/auth/me', { credentials: 'same-origin', headers: { Accept: 'application/json' } });

        if (response.status === 401) {
            reportOk();
            handleUnauthenticated();
        } else if (response.ok) {
            reportOk();
        } else if (response.status >= 500) {
            reportDown();
        }
    } catch {
        reportDown();
    }
}

export const SIGNED_OUT_PATH = '/signed-out';

/** POST /auth/logout, then to Radiance ID's end-session address when it has one, else to the signed-out screen */
export async function signOut(): Promise<void> {
    let next = SIGNED_OUT_PATH;

    try {
        const response = await fetch('/auth/logout', {
            method: 'POST',
            credentials: 'same-origin',
            headers: { 'X-Flow-CSRF': '1' },
        });
        const body = (await response.json()) as { end_session_url?: string | null };

        if (typeof body.end_session_url === 'string' && body.end_session_url !== '') {
            next = body.end_session_url;
        }
    } catch {
        // the answer had no body: the signed-out screen is the next stop anyway
    } finally {
        nav.assign(next);
    }
}
