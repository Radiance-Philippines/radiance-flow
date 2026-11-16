/*
 * Whether Flow answers right now. Every call to Flow reports here: an answer sets `lastOk`, a dropped connection or
 * a 5xx sets `down`. The app shows one notice while it is down (the last data stays on screen) and keeps trying.
 */
import { useSyncExternalStore } from 'react';

export type Connection = { down: boolean; since: number | null; lastOk: number | null };

let state: Connection = { down: false, since: null, lastOk: null };
const listeners = new Set<() => void>();

const set = (next: Connection) => {
    state = next;
    listeners.forEach((cb) => cb());
};

export const reportOk = (now = Date.now()): void => {
    if (state.down || state.lastOk === null || now - state.lastOk > 1000) {
        set({ down: false, since: null, lastOk: now });
    }
};

export const reportDown = (now = Date.now()): void => {
    if (!state.down) {
        set({ down: true, since: now, lastOk: state.lastOk });
    }
};

export const resetConnection = (): void => set({ down: false, since: null, lastOk: null });

export const getConnection = (): Connection => state;

export function useConnection(): Connection {
    return useSyncExternalStore(
        (cb) => {
            listeners.add(cb);

            return () => {
                listeners.delete(cb);
            };
        },
        () => state,
    );
}
