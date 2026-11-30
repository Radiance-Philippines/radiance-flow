import '@testing-library/jest-dom/vitest';
import { cleanup } from '@testing-library/react';
import { afterEach } from 'vitest';

// jsdom has no matchMedia / ResizeObserver / scrollIntoView (the table and some parts ask for them)
if (!window.matchMedia) {
    window.matchMedia = ((query: string) => ({
        matches: false,
        media: query,
        onchange: null,
        addEventListener: () => undefined,
        removeEventListener: () => undefined,
        addListener: () => undefined,
        removeListener: () => undefined,
        dispatchEvent: () => false,
    })) as typeof window.matchMedia;
}

class NoopObserver {
    observe() {}
    unobserve() {}
    disconnect() {}
}

globalThis.ResizeObserver ??= NoopObserver as unknown as typeof ResizeObserver;
Element.prototype.scrollIntoView ??= () => undefined;
Element.prototype.hasPointerCapture ??= () => false;

// the UI SDK popups (the app drawer in the header) ask for the popover API and animations jsdom lacks
HTMLElement.prototype.showPopover = function () {};
HTMLElement.prototype.hidePopover = function () {};
Element.prototype.getAnimations = () => [];
Element.prototype.checkVisibility = () => true;
document.head.append(
    Object.assign(document.createElement('style'), { textContent: '[popover] { display: block !important }' }),
);

// modal dialogs and sheets lock page scroll through CSS.supports, which jsdom lacks
const css = (globalThis as { CSS?: { supports?: (...args: string[]) => boolean } }).CSS ?? {};
css.supports ??= () => false;
(globalThis as { CSS?: unknown }).CSS = css;

afterEach(() => cleanup());
