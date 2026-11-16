import { useSyncExternalStore } from 'react';

/** Whether a media query matches now, and again when it changes */
export function useMedia(query: string): boolean {
    return useSyncExternalStore(
        (cb) => {
            const mql = window.matchMedia(query);
            mql.addEventListener('change', cb);

            return () => mql.removeEventListener('change', cb);
        },
        () => window.matchMedia(query).matches,
        () => false,
    );
}
