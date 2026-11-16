import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { LineChart } from '@/components/chart';

const now = Math.floor(new Date('2026-11-16T13:00:00Z').getTime() / 1000);

function render1h() {
    const t = Array.from({ length: 61 }, (_, i) => now - 3600 + i * 60);

    return render(
        <LineChart
            title="Jobs finished per minute, last hour"
            t={t}
            span={60}
            series={[{ name: 'ribs', color: '#f38a35', values: t.map((_, i) => i % 7) }]}
            format={(v) => String(Math.round(v))}
        />,
    );
}

describe('LineChart', () => {
    it('draws axis text at the page’s small text size, not scaled with the width', () => {
        const { container } = render1h();
        const svg = container.querySelector('svg') as SVGSVGElement;

        // drawn at its real pixel size (viewBox = width x height), so 12 px text stays 12 px
        expect(svg.getAttribute('viewBox')).toBe(`0 0 ${svg.getAttribute('width')} ${svg.getAttribute('height')}`);
        const texts = [...container.querySelectorAll('text')];

        expect(texts.length).toBeGreaterThan(3);
        texts.forEach((t) => expect(t.getAttribute('font-size')).toBe('12'));
    });

    it('thins the x ticks so they never repeat or touch', () => {
        const { container } = render1h();
        const labels = [...container.querySelectorAll('text')]
            .filter((t) => /(AM|PM)/.test(t.textContent ?? ''))
            .map((t) => t.textContent);

        expect(labels.length).toBeGreaterThanOrEqual(2);
        expect(labels.length).toBeLessThanOrEqual(6);
        expect(new Set(labels).size).toBe(labels.length);
        // an hour is shown with its minutes, so "9 PM9 PM9 PM" can't happen
        labels.forEach((l) => expect(l).toMatch(/:\d\d/));
    });
});
