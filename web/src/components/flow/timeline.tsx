/*
 * Events on a time axis, drawn on a CANVAS (adapted from store-loco's shared timeline).
 *
 * WHY CANVAS. One absolutely-positioned button per event, rebuilt by React every second as the axis moves, is a
 * hundred and fifty nodes for a six-hour window and lags. Canvas draws the whole chart in one pass and costs about the
 * same for ten dots or ten thousand; the only DOM left is the row gutter, the axis labels and ONE readout.
 *
 * ACCESSIBILITY. A canvas has nothing for a screen reader to walk, so three things carry that: the canvas is a labelled
 * `role="img"` summary, it is focusable and arrow-steppable with the focused dot announced in a live region, and the
 * Schedules page offers the same data as a real list (the timeline is the second reading, never the only one).
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ReactNode } from 'react';
import { Link } from '@/components/link';
import { cn } from '@/lib/utils';

export type TimelineTone = 'ok' | 'error' | 'warn' | 'accent' | 'muted' | 'idle';

export type TimelineItem = {
    id: string;
    /** ms since the epoch */
    at: number;
    tone: TimelineTone;
    /** The readout's lines */
    detail: ReactNode;
    /** Spoken when the dot is focused */
    label: string;
    /** Where the readout's link goes (a job or a run), and what it says */
    href?: string;
    hrefLabel?: string;
};

export type TimelineRow = {
    id: string;
    label: string;
    sublabel?: ReactNode;
    items: TimelineItem[];
    /** A schedule that is off: its row is greyed */
    dim?: boolean;
};

/*
 * ONE palette, in two forms: a canvas cannot take a Tailwind class and a legend cannot take a resolved colour, so a
 * tone is a name and this maps it to both. `var(...)` entries are resolved against the theme at draw time.
 */
const TONES: Record<TimelineTone, { css: string; dot: string }> = {
    ok: { css: 'oklch(0.627 0.194 149.214)', dot: 'bg-green-600' },
    error: { css: 'oklch(0.637 0.237 25.331)', dot: 'bg-red-500' },
    warn: { css: 'oklch(0.769 0.188 70.08)', dot: 'bg-amber-500' },
    accent: { css: 'oklch(0.685 0.169 237.323)', dot: 'bg-sky-500' },
    muted: { css: 'var(--muted-foreground)', dot: 'bg-muted-foreground/60' },
    // upcoming: an outline, not a fill (the border colour alone is too faint to see on a card)
    idle: { css: 'var(--muted-foreground)', dot: 'border-2 border-muted-foreground/70 bg-card' },
};

/** The legend paints from the same palette as the canvas */
export const toneClass = (tone: TimelineTone): string => TONES[tone].dot;

/** Minute steps a gridline may use, coarsest last. Starts below a minute: the window goes down to 15 s. */
const STEPS = [1 / 12, 1 / 6, 1 / 4, 1 / 2, 1, 5, 10, 15, 30, 60, 120, 180, 360, 720, 1440];
const TARGET = 12;
const LABEL_ROOM = 44;

const ROW_HEIGHT = 44;
const ROW_GAP = 4;
const TOP = 30;
const DOT = 5;
const HIT = 9;
const READOUT = 110;

const ZONE = 'Asia/Manila';

const clock = (at: number, seconds: boolean): string =>
    new Date(at).toLocaleTimeString('en-US', {
        hour: seconds ? undefined : 'numeric',
        minute: '2-digit',
        second: seconds ? '2-digit' : undefined,
        timeZone: ZONE,
    });

type Placed = { item: TimelineItem; row: number; x: number };

export function Timeline({
    rows,
    start,
    end,
    now,
    'data-testid': testId,
}: {
    rows: TimelineRow[];
    start: number;
    end: number;
    now?: number;
    'data-testid'?: string;
}) {
    const canvas = useRef<HTMLCanvasElement>(null);
    const wrap = useRef<HTMLDivElement>(null);
    const placed = useRef<Placed[]>([]);
    const [width, setWidth] = useState(0);
    const [hover, setHover] = useState<string | null>(null);
    // a click or Enter pins the readout so its link can be used
    const [pinned, setPinned] = useState<string | null>(null);
    // bumped when the theme changes: canvas is painted, not styled, so a new colour needs a repaint
    const [theme, setTheme] = useState(0);

    useEffect(() => {
        const node = wrap.current;

        if (!node || typeof ResizeObserver === 'undefined') {
            return;
        }

        const observer = new ResizeObserver(([entry]) => setWidth(entry.contentRect.width));

        observer.observe(node);

        return () => observer.disconnect();
    }, []);

    useEffect(() => {
        const observer = new MutationObserver(() => setTheme((n) => n + 1));

        observer.observe(document.documentElement, { attributes: true, attributeFilter: ['class', 'style'] });

        return () => observer.disconnect();
    }, []);

    const height = TOP + rows.length * (ROW_HEIGHT + ROW_GAP);
    const span = Math.max(1, end - start);
    const x = useCallback((at: number): number => ((at - start) / span) * width, [start, span, width]);

    // gridlines on wall-clock boundaries (:00, :05 …), not offsets from either end
    const minutes = span / 60000;
    const step = STEPS.find((c) => minutes / c <= TARGET) ?? STEPS[STEPS.length - 1];
    const stepMs = step * 60000;
    const ticks = useMemo(() => {
        const out: number[] = [];

        for (let at = Math.ceil(start / stepMs) * stepMs; at <= end; at += stepMs) {
            out.push(at);
        }

        return out;
    }, [start, end, stepMs]);

    const labelled = width === 0 || width / Math.max(1, ticks.length) >= LABEL_ROOM;
    const nowX = now !== undefined && now >= start && now <= end ? x(now) : null;

    // ── Paint ─────────────────────────────────────────────────────────────────────────────────────
    useEffect(() => {
        const node = canvas.current;
        const context = node?.getContext('2d');

        if (!node || !context || width === 0) {
            return;
        }

        const ratio = window.devicePixelRatio || 1;

        node.width = Math.floor(width * ratio);
        node.height = Math.floor(height * ratio);
        context.setTransform(ratio, 0, 0, ratio, 0, 0);
        context.clearRect(0, 0, width, height);

        const styles = getComputedStyle(document.documentElement);
        const resolve = (value: string): string =>
            value.startsWith('var(') ? styles.getPropertyValue(value.slice(4, -1)).trim() || '#888' : value;

        context.lineWidth = 1;
        context.globalAlpha = 0.6;
        context.strokeStyle = resolve('var(--border)');

        for (const at of ticks) {
            const left = Math.round(x(at)) + 0.5;

            context.beginPath();
            context.moveTo(left, TOP - 8);
            context.lineTo(left, height);
            context.stroke();
        }

        for (let row = 0; row < rows.length; row++) {
            const y = TOP + row * (ROW_HEIGHT + ROW_GAP) + ROW_HEIGHT / 2 + 0.5;

            context.beginPath();
            context.moveTo(0, y);
            context.lineTo(width, y);
            context.stroke();
        }

        context.globalAlpha = 1;

        if (nowX !== null) {
            context.strokeStyle = resolve('var(--primary)');
            context.beginPath();
            context.moveTo(Math.round(nowX) + 0.5, TOP - 12);
            context.lineTo(Math.round(nowX) + 0.5, height);
            context.stroke();
        }

        const card = resolve('var(--card)');
        const next: Placed[] = [];

        for (let row = 0; row < rows.length; row++) {
            const y = TOP + row * (ROW_HEIGHT + ROW_GAP) + ROW_HEIGHT / 2;

            for (const item of rows[row].items) {
                const left = x(item.at);

                context.globalAlpha = rows[row].dim ? 0.4 : 1;
                context.beginPath();
                context.arc(left, y, DOT, 0, Math.PI * 2);
                // stroked in the card colour so two dots a second apart still read as two
                context.strokeStyle = card;
                context.lineWidth = 3;
                context.stroke();

                if (item.tone === 'idle') {
                    context.fillStyle = card;
                    context.fill();
                    context.strokeStyle = resolve(TONES.idle.css);
                    context.lineWidth = 1.75;
                    context.beginPath();
                    context.arc(left, y, DOT - 0.9, 0, Math.PI * 2);
                    context.stroke();
                } else {
                    context.fillStyle = resolve(TONES[item.tone].css);
                    context.fill();
                }

                if (item.id === (pinned ?? hover)) {
                    context.globalAlpha = 1;
                    context.strokeStyle = resolve('var(--ring)');
                    context.lineWidth = 2;
                    context.beginPath();
                    context.arc(left, y, DOT + 3.5, 0, Math.PI * 2);
                    context.stroke();
                }

                context.globalAlpha = 1;
                context.lineWidth = 1;
                next.push({ item, row, x: left });
            }
        }

        placed.current = next;
    }, [rows, width, height, x, nowX, theme, ticks, hover, pinned]);

    // ── Hit testing ───────────────────────────────────────────────────────────────────────────────
    const pick = useCallback((px: number, py: number): Placed | null => {
        let best: Placed | null = null;
        let closest = Infinity;

        for (const candidate of placed.current) {
            const y = TOP + candidate.row * (ROW_HEIGHT + ROW_GAP) + ROW_HEIGHT / 2;

            if (Math.abs(py - y) > ROW_HEIGHT / 2) {
                continue;
            }

            const distance = Math.abs(px - candidate.x);

            if (distance <= HIT && distance < closest) {
                closest = distance;
                best = candidate;
            }
        }

        return best;
    }, []);

    const at = (event: { clientX: number; clientY: number; currentTarget: HTMLElement }) => {
        const box = event.currentTarget.getBoundingClientRect();

        return pick(event.clientX - box.left, event.clientY - box.top);
    };

    const count = rows.reduce((n, row) => n + row.items.length, 0);
    const summary = `Timeline of ${count} ${count === 1 ? 'run' : 'runs'} across ${rows.length} ${
        rows.length === 1 ? 'schedule' : 'schedules'
    }${nowX !== null ? ', with the current time marked' : ''}.`;
    const active = pinned ?? hover;
    const current = active === null ? undefined : placed.current.find((p) => p.item.id === active);

    const move = (to: Placed | undefined) => {
        if (to) {
            setHover(to.item.id);
            setPinned(null);
        }
    };

    return (
        <div data-testid={testId}>
            <div className="flex gap-2 sm:gap-3">
                <div className="flex w-24 shrink-0 flex-col gap-1 sm:w-48" style={{ paddingTop: `${TOP}px` }}>
                    {rows.map((row) => (
                        <div
                            key={row.id}
                            className={cn('flex min-w-0 flex-col justify-center', row.dim && 'text-muted-foreground')}
                            style={{ height: `${ROW_HEIGHT + ROW_GAP}px` }}
                            data-testid="timeline-row"
                            data-dim={row.dim ? 'true' : undefined}
                        >
                            <span className="line-clamp-1 text-[11px] leading-tight font-medium [overflow-wrap:anywhere]">
                                {row.label}
                            </span>
                            {row.sublabel !== undefined && (
                                <span className="line-clamp-2 text-[10px] leading-tight text-muted-foreground [overflow-wrap:anywhere]">
                                    {row.sublabel}
                                </span>
                            )}
                        </div>
                    ))}
                </div>

                <div ref={wrap} className="relative min-w-0 flex-1" data-testid="chart-axis">
                    <canvas
                        ref={canvas}
                        role="img"
                        aria-label={summary}
                        tabIndex={0}
                        className="block w-full rounded-lg focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
                        style={{ height: `${height}px` }}
                        data-testid="timeline-canvas"
                        data-events={count}
                        data-rows={rows.length}
                        onMouseMove={(event) => {
                            if (pinned !== null) {
                                return;
                            }

                            const found = at(event);

                            setHover((cur) => (cur === (found?.item.id ?? null) ? cur : (found?.item.id ?? null)));
                        }}
                        onMouseLeave={() => setHover(null)}
                        onBlur={() => {
                            setHover(null);
                        }}
                        onClick={(event) => {
                            const found = at(event);

                            setPinned(found && found.item.id !== pinned ? found.item.id : null);
                            setHover(found?.item.id ?? null);
                        }}
                        onKeyDown={(event) => {
                            const order = placed.current;
                            const index = order.findIndex((p) => p.item.id === active);

                            if (event.key === 'Escape') {
                                setPinned(null);
                                setHover(null);

                                return;
                            }

                            if (event.key === 'Enter' || event.key === ' ') {
                                event.preventDefault();

                                if (current) {
                                    setPinned(pinned === null ? current.item.id : null);
                                } else {
                                    move(order[0]);
                                }

                                return;
                            }

                            if (event.key === 'ArrowRight' || event.key === 'ArrowLeft') {
                                event.preventDefault();
                                move(
                                    order[
                                        event.key === 'ArrowRight'
                                            ? Math.min(order.length - 1, index + 1)
                                            : Math.max(0, index - 1)
                                    ],
                                );
                            } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
                                event.preventDefault();

                                if (!current) {
                                    move(order[0]);

                                    return;
                                }

                                // the nearest dot in time, one row down or up
                                const to = current.row + (event.key === 'ArrowDown' ? 1 : -1);
                                const candidates = order.filter((p) => p.row === to);

                                move(
                                    candidates.sort(
                                        (a, b) => Math.abs(a.x - current.x) - Math.abs(b.x - current.x),
                                    )[0],
                                );
                            }
                        }}
                    />

                    {labelled &&
                        ticks
                            .filter((t) => {
                                const left = x(t);

                                // the `now` pill owns its slice of the label row
                                return (
                                    left > width * 0.03 &&
                                    left < width * 0.97 &&
                                    (nowX === null || Math.abs(left - nowX) > 26)
                                );
                            })
                            .map((t) => (
                                <span
                                    key={t}
                                    className="pointer-events-none absolute top-1 -translate-x-1/2 text-[10px] text-muted-foreground tabular-nums"
                                    style={{ left: `${x(t)}px` }}
                                >
                                    {clock(t, stepMs < 60000)}
                                </span>
                            ))}

                    {nowX !== null && (
                        <span
                            className="pointer-events-none absolute top-0 -translate-x-1/2 rounded-full bg-primary px-2 py-0.5 text-[10px] font-medium text-primary-foreground"
                            style={{ left: `${nowX}px` }}
                        >
                            now
                        </span>
                    )}

                    {current &&
                        (() => {
                            const markerY = TOP + current.row * (ROW_HEIGHT + ROW_GAP) + ROW_HEIGHT / 2;
                            // flips below when there is no room above, so it never covers the toolbar
                            const above = markerY > READOUT;
                            const item = current.item;

                            return (
                                <div
                                    role="group"
                                    aria-label={item.label}
                                    data-testid="timeline-readout"
                                    data-pinned={pinned !== null}
                                    className={cn(
                                        'absolute z-20 flex w-56 flex-col gap-0.5 rounded-xl border bg-popover px-3 py-2 text-xs text-popover-foreground shadow-md',
                                        pinned === null && 'pointer-events-none',
                                        above && '-translate-y-full',
                                    )}
                                    style={{
                                        left: `clamp(0px, ${current.x - 112}px, calc(100% - 14rem))`,
                                        top: `${above ? markerY - DOT - 8 : markerY + DOT + 8}px`,
                                    }}
                                >
                                    {item.detail}
                                    {item.href && (
                                        <Link
                                            href={item.href}
                                            tabIndex={pinned === null ? -1 : 0}
                                            className="mt-1 inline-flex items-center gap-1 self-start rounded-full border px-2 py-0.5 font-medium underline-offset-2 hover:bg-muted"
                                        >
                                            {item.hrefLabel ?? 'Open'}
                                            {pinned === null && (
                                                <span className="font-normal text-muted-foreground">(click the dot)</span>
                                            )}
                                        </Link>
                                    )}
                                </div>
                            );
                        })()}
                </div>
            </div>

            {/* what the canvas cannot say for itself: the focused dot, announced as it changes */}
            <span className="sr-only" aria-live="polite">
                {current?.item.label ?? ''}
            </span>
        </div>
    );
}
