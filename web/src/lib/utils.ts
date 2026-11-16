import { clsx } from 'clsx';
import type { ClassValue } from 'clsx';
import { twMerge } from 'tailwind-merge';

export function cn(...inputs: ClassValue[]) {
    return twMerge(clsx(inputs));
}

/** How long a search-as-you-type waits after the last key before it asks the server (one request, not one a key). */
export const SEARCH_DEBOUNCE_MS = 300;
