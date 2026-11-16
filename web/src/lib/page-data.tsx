/*
 * Gives a page its data the way the admin's Inertia pages got theirs: `now` props at once, `deferred` props after the
 * page shows (undefined → skeleton; then Flow's answer or `{error, offline}`). A new address keeps what is on screen
 * while the next page of it loads (a table shows "busy"); a different page starts from skeletons.
 */
import type { ComponentType } from 'react';
import { createContext, useContext, useEffect, useMemo, useRef, useState } from 'react';
import { useLocation, useParams, useSearchParams } from 'react-router';
import { ApiError, plain } from '@/lib/api';
import { isError } from '@/components/flow/types';
import type { Loader } from '@/lib/loaders';
import { emitSettled, onReload } from '@/lib/router';
import type { Me } from '@/lib/session';

/* ------------------------------------------------------------------------------------------------- who */

const MeContext = createContext<Me | null>(null);

export const MeProvider = MeContext.Provider;

export const useMe = (): Me | null => useContext(MeContext);

/** Only the owner changes things; staff look. (Flow enforces it too.) */
export const useIsOwner = (): boolean => useContext(MeContext)?.role === 'owner';

/* ---------------------------------------------------------------------------------------------- loading */

export const failure = (e: unknown) => ({
    error: plain(e),
    offline: e instanceof ApiError ? e.offline : false,
    denied: e instanceof ApiError ? e.denied : false,
    ended: e instanceof ApiError ? e.code === 'unauthenticated' : false,
});

type Props = Record<string, unknown>;

export function useLoader(loader: Loader, resetKey: string): Props {
    const params = useParams();
    const [search] = useSearchParams();
    const [props, setProps] = useState<Props>({});
    const [tick, setTick] = useState(0);
    const last = useRef({ resetKey, run: 0 });
    const searchKey = search.toString();
    const paramsKey = JSON.stringify(params);

    useEffect(() => onReload(() => setTick((t) => t + 1)), []);

    const loaded = useMemo(
        () => loader({ params, search: new URLSearchParams(searchKey) }),
        // eslint-disable-next-line react-hooks/exhaustive-deps
        [loader, searchKey, paramsKey],
    );

    useEffect(() => {
        const run = ++last.current.run;
        const fresh = last.current.resetKey !== resetKey;

        last.current.resetKey = resetKey;

        const entries = Object.entries(loaded.deferred);

        // props known now; deferred ones keep what is shown, or start empty on a different page
        setProps((old) => ({
            ...(fresh ? {} : old),
            ...loaded.now,
            ...Object.fromEntries(
                entries.map(([k, thunk]) => [k, thunk === null ? null : fresh ? undefined : old[k]]),
            ),
        }));

        let pending = entries.filter(([, thunk]) => thunk !== null).length;

        if (pending === 0) {
            queueMicrotask(emitSettled);

            return;
        }

        for (const [key, thunk] of entries) {
            if (thunk === null) {
                continue;
            }

            thunk()
                .then(
                    (answer) => ({ answer }),
                    (e: unknown) => ({ e }),
                )
                .then((r) => {
                    if (last.current.run !== run) {
                        return;
                    }

                    setProps((old) => {
                        if ('e' in r) {
                            // Flow dropped after the page loaded: keep what it last said (the notice says so)
                            const had = old[key] !== undefined && old[key] !== null && !isError(old[key] as never);

                            if (had && r.e instanceof ApiError && r.e.offline) {
                                return old;
                            }

                            return { ...old, [key]: failure(r.e) };
                        }

                        return { ...old, [key]: r.answer };
                    });

                    if (--pending === 0) {
                        emitSettled();
                    }
                });
        }
    }, [loaded, resetKey, tick]);

    const absent = Object.fromEntries(
        Object.entries(loaded.deferred)
            .filter(([, thunk]) => thunk === null)
            .map(([k]) => [k, null]),
    );

    return { ...props, ...absent, ...loaded.now };
}

/** A route's element: the page with its loader's props (and `canChange`: the owner) */
export function FlowRoute({
    loader,
    page: Page,
    scope,
}: {
    loader: Loader;
    // eslint-disable-next-line @typescript-eslint/no-explicit-any
    page: ComponentType<any>;
    /** pages that share one screen (the job sheet is /jobs/:id over /jobs) keep their data between addresses */
    scope?: string;
}) {
    const { pathname } = useLocation();
    const owner = useIsOwner();
    const params = useParams();
    const props = useLoader(loader, scope ?? pathname);

    return <Page canChange={owner} {...props} routeParams={params} />;
}
