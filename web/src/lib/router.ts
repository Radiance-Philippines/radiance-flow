/*
 * The small `router` the ported pages call (`router.get`, `.post`, `.visit`, `.reload`, `.replace`), on top of
 * react-router. A visit changes the address and waits for the page's data to settle (so a table can show "busy");
 * a change (post, put, delete) is run by lib/actions.ts, then the visible data is read again.
 */
import { toast } from 'sonner';
import type { SecretOnce } from '@/components/flow/types';
import { plain } from '@/lib/api';
import { FieldFailure, handlers } from '@/lib/actions';
import { parseAction } from '@/lib/routes';

export type Visit = {
    method?: 'get' | 'post' | 'put' | 'patch' | 'delete';
    data?: Record<string, unknown>;
    replace?: boolean;
    preserveScroll?: boolean;
    preserveState?: boolean;
    only?: string[];
    onStart?: () => void;
    onFinish?: () => void;
    onSuccess?: () => void;
    onError?: (errors: Record<string, string>) => void;
};

/* ------------------------------------------------------------------------------------------------- the bus */

type Bus = {
    navigate: ((url: string, replace: boolean) => void) | null;
    reload: Set<() => void>;
    settled: Set<() => void>;
    secret: Set<(s: SecretOnce) => void>;
    changed: Set<() => void>;
};

const bus: Bus = { navigate: null, reload: new Set(), settled: new Set(), secret: new Set(), changed: new Set() };

/** The app gives the router its navigate function once */
export function bindNavigate(fn: (url: string, replace: boolean) => void): void {
    bus.navigate = fn;
}

const subscribe = <T extends (...a: never[]) => void>(set: Set<T>, cb: T) => {
    set.add(cb);

    return () => {
        set.delete(cb);
    };
};

/** The data loader listens: someone asked for the visible data again */
export const onReload = (cb: () => void) => subscribe(bus.reload, cb);

/** The data loader says: everything visible has settled (answered or failed) */
export const emitSettled = (): void => bus.settled.forEach((cb) => cb());

/** A one-time secret to show (a hook's, a registration code, a token) */
export const onSecret = (cb: (s: SecretOnce) => void) => subscribe(bus.secret, cb);

const settled = (timeoutMs = 20_000): Promise<void> =>
    new Promise((resolve) => {
        const done = () => {
            bus.settled.delete(done);
            clearTimeout(timer);
            resolve();
        };
        const timer = setTimeout(done, timeoutMs);

        bus.settled.add(done);
    });

const here = (): string => `${window.location.pathname}${window.location.search}`;

/* ---------------------------------------------------------------------------------------------- the router */

function visit(url: string, o: Visit = {}): Promise<void> {
    const method = o.method ?? 'get';

    if (method !== 'get') {
        return change(url, method, o.data ?? {}, o);
    }

    o.onStart?.();

    // the same address: nothing to navigate to, read the data again
    const wait = settled();

    if (url === here()) {
        bus.reload.forEach((cb) => cb());
    } else {
        bus.navigate?.(url, o.replace === true);
    }

    return wait.then(() => {
        o.onSuccess?.();
        o.onFinish?.();
    });
}

async function change(url: string, method: string, data: Record<string, unknown>, o: Visit): Promise<void> {
    const a = parseAction(url);
    const handler = a ? handlers[a.name] : undefined;

    o.onStart?.();

    try {
        if (!handler || !a) {
            throw new Error(`Unknown change ${method} ${url}`);
        }

        const result = await handler(a.key, data);

        toast.success(result.message);

        if (result.secret) {
            bus.secret.forEach((cb) => cb(result.secret as SecretOnce));
        }

        bus.changed.forEach((cb) => cb());

        if (result.to) {
            bus.navigate?.(result.to, false);
        } else {
            bus.reload.forEach((cb) => cb());
        }

        o.onSuccess?.();
    } catch (e) {
        if (e instanceof FieldFailure) {
            o.onError?.({ [e.field]: e.message });
        } else {
            // Flow refused the change (or could not be reached): shown as a toast, and as the `flow` error
            const message = plain(e);

            toast.error(message);
            o.onError?.({ flow: message });
        }
    } finally {
        o.onFinish?.();
    }
}

export const router = {
    visit,
    get: (url: string, _data: Record<string, unknown> = {}, o: Visit = {}) => visit(url, { ...o, method: 'get' }),
    post: (url: string, data: Record<string, unknown> = {}, o: Visit = {}) => visit(url, { ...o, method: 'post', data }),
    put: (url: string, data: Record<string, unknown> = {}, o: Visit = {}) => visit(url, { ...o, method: 'put', data }),
    patch: (url: string, data: Record<string, unknown> = {}, o: Visit = {}) => visit(url, { ...o, method: 'patch', data }),
    delete: (url: string, o: Visit = {}) => visit(url, { ...o, method: 'delete' }),
    /** The same page, its data read again (live updates, Try again) */
    reload: (o: Pick<Visit, 'onStart' | 'onFinish' | 'only' | 'preserveScroll'> = {}): Promise<void> => {
        o.onStart?.();
        const wait = settled();

        bus.reload.forEach((cb) => cb());

        return wait.then(() => o.onFinish?.());
    },
    /** Change the address without a new history entry (a table's sort or search) */
    replace: ({ url }: { url: string; preserveScroll?: boolean; preserveState?: boolean }): void => {
        bus.navigate?.(url, true);
    },
};
