/**
 * Live traffic chart — smooth SVG area chart for upload / download throughput.
 *
 * Design notes
 *  - Width is measured with a ResizeObserver and every coordinate is computed in
 *    CSS pixels, so strokes, dashes and labels stay crisp on every breakpoint
 *    (a stretched `viewBox` would smear all three).
 *  - Curves are Catmull-Rom converted to cubic Béziers, then clamped inside the
 *    plot area so a spike cannot bow below the baseline.
 *  - Colours come from the shared HSL tokens (`--c-success`, `--c-primary`), so
 *    Light / Dark mode is inherited with zero JS.
 */
import { useEffect, useId, useMemo, useRef, useState } from 'react';
import type { RefObject } from 'react';
import { useT } from '../i18n';
import type { TrafficPoint } from '../types/clash';

/* ------------------------------------------------------------------------- *
 * Formatters (shared with Dashboard / AppProxy)
 * ------------------------------------------------------------------------- */

const BYTE_UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'] as const;

/** 1536 -> "1.5 KB" (binary units, the convention every Clash GUI uses). */
export function formatBytes(bytes: number, digits = 1): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return '0 B';
  const exponent = Math.min(Math.floor(Math.log(bytes) / Math.log(1024)), BYTE_UNITS.length - 1);
  const value = bytes / 1024 ** exponent;
  const precision = exponent === 0 ? 0 : value >= 100 ? 0 : digits;
  return `${value.toFixed(precision)} ${BYTE_UNITS[exponent]}`;
}

/** Bytes/second -> "1.5 MB/s". */
export function formatSpeed(bytesPerSecond: number, digits = 1): string {
  return `${formatBytes(bytesPerSecond, digits)}/s`;
}

/* ------------------------------------------------------------------------- *
 * Geometry helpers
 * ------------------------------------------------------------------------- */

/** Round a peak up to the next 1/2/5 × 10ⁿ so the gridlines read cleanly. */
function niceCeil(value: number): number {
  if (!Number.isFinite(value) || value <= 0) return 1024;
  const magnitude = 10 ** Math.floor(Math.log10(value));
  const normalised = value / magnitude;
  const step = normalised <= 1 ? 1 : normalised <= 2 ? 2 : normalised <= 5 ? 5 : 10;
  return step * magnitude;
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

/**
 * Catmull-Rom → cubic Bézier through `points`, with control points clamped to
 * the vertical plot range so the curve never overshoots the baseline.
 */
function smoothPath(points: Array<[number, number]>, minY: number, maxY: number): string {
  if (points.length === 0) return '';
  if (points.length === 1) return `M ${points[0][0]} ${points[0][1]}`;

  const tension = 0.2;
  let path = `M ${points[0][0]} ${points[0][1]}`;

  for (let index = 0; index < points.length - 1; index += 1) {
    const p0 = points[index - 1] ?? points[index];
    const p1 = points[index];
    const p2 = points[index + 1];
    const p3 = points[index + 2] ?? p2;

    const c1x = p1[0] + (p2[0] - p0[0]) * tension;
    const c1y = clamp(p1[1] + (p2[1] - p0[1]) * tension, minY, maxY);
    const c2x = p2[0] - (p3[0] - p1[0]) * tension;
    const c2y = clamp(p2[1] - (p3[1] - p1[1]) * tension, minY, maxY);

    path += ` C ${c1x.toFixed(2)} ${c1y.toFixed(2)}, ${c2x.toFixed(2)} ${c2y.toFixed(2)}, ${p2[0].toFixed(2)} ${p2[1].toFixed(2)}`;
  }

  return path;
}

/** Measure an element's content-box width, re-measuring on layout changes. */
function useMeasuredWidth<T extends HTMLElement>(): [RefObject<T>, number] {
  const ref = useRef<T>(null);
  const [width, setWidth] = useState(0);

  useEffect(() => {
    const element = ref.current;
    if (!element) return;

    const measure = () => setWidth(element.clientWidth);
    measure();

    if (typeof ResizeObserver === 'undefined') {
      window.addEventListener('resize', measure);
      return () => window.removeEventListener('resize', measure);
    }

    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  return [ref, width];
}

/* ------------------------------------------------------------------------- *
 * Component
 * ------------------------------------------------------------------------- */

export interface TrafficChartProps {
  /** Rolling samples, oldest first (see `MAX_TRAFFIC_SAMPLES`). */
  history: TrafficPoint[];
  /** Cumulative uploaded bytes, rendered in the footer. */
  upTotal?: number;
  /** Cumulative downloaded bytes, rendered in the footer. */
  downTotal?: number;
  /** Animates the "live" badge and changes the empty-state copy. */
  running?: boolean;
  /** Plot height in CSS pixels (excludes header / footer). */
  height?: number;
  className?: string;
}

const PAD = { top: 14, right: 10, bottom: 22, left: 54 } as const;
const GRID_ROWS = 3;

export function TrafficChart({
  history,
  upTotal = 0,
  downTotal = 0,
  running = false,
  height = 168,
  className = '',
}: TrafficChartProps) {
  const [containerRef, containerWidth] = useMeasuredWidth<HTMLDivElement>();
  const { t } = useT();
  const rawId = useId();
  const gradientId = `traffic-${rawId.replace(/[^a-zA-Z0-9_-]/g, '')}`;

  const width = Math.max(containerWidth, 220);
  const plotWidth = Math.max(width - PAD.left - PAD.right, 10);
  const plotHeight = Math.max(height - PAD.top - PAD.bottom, 10);
  const baseY = PAD.top + plotHeight;

  const latest = history.length > 0 ? history[history.length - 1] : null;
  const upSpeed = latest?.up ?? 0;
  const downSpeed = latest?.down ?? 0;

  const { maxValue, downloadLine, downloadArea, uploadLine, uploadArea } = useMemo(() => {
    const peak = history.reduce((acc, point) => Math.max(acc, point.up, point.down), 0);
    const ceiling = niceCeil(Math.max(peak, 1024));

    const toX = (index: number) =>
      PAD.left + (index / Math.max(history.length - 1, 1)) * plotWidth;
    const toY = (value: number) => baseY - clamp(value / ceiling, 0, 1) * plotHeight;

    const downPoints = history.map<[number, number]>((point, index) => [
      toX(index),
      toY(point.down),
    ]);
    const upPoints = history.map<[number, number]>((point, index) => [toX(index), toY(point.up)]);

    const line = (points: Array<[number, number]>) => smoothPath(points, PAD.top, baseY);
    const area = (points: Array<[number, number]>) => {
      if (points.length === 0) return '';
      const first = points[0];
      const last = points[points.length - 1];
      return `${line(points)} L ${last[0].toFixed(2)} ${baseY} L ${first[0].toFixed(2)} ${baseY} Z`;
    };

    return {
      maxValue: ceiling,
      downloadLine: line(downPoints),
      downloadArea: area(downPoints),
      uploadLine: line(upPoints),
      uploadArea: area(upPoints),
    };
  }, [history, plotWidth, plotHeight, baseY]);

  const hasData = history.length > 1;
  const total = upTotal + downTotal;

  return (
    <div className={className}>
      {/* ---------------------------------------------------------- header */}
      <div className="mb-2 flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="flex items-center gap-2">
          <span className="text-sm font-semibold text-foreground">{t('traffic.title')}</span>
          {running && (
            <span className="badge bg-success/10 text-success">
              <span className="size-1.5 animate-pulse-soft rounded-full bg-success" />
              live
            </span>
          )}
        </div>

        <div className="flex items-center gap-4 text-xs">
          <span className="flex items-center gap-1.5">
            <span className="size-2 rounded-full bg-success" />
            <span className="text-muted-foreground">↑</span>
            <span className="font-mono font-medium tabular-nums text-foreground">
              {formatSpeed(upSpeed)}
            </span>
          </span>
          <span className="flex items-center gap-1.5">
            <span className="size-2 rounded-full bg-primary" />
            <span className="text-muted-foreground">↓</span>
            <span className="font-mono font-medium tabular-nums text-foreground">
              {formatSpeed(downSpeed)}
            </span>
          </span>
        </div>
      </div>

      {/* ----------------------------------------------------------- plot */}
      <div ref={containerRef} className="relative w-full" style={{ height }}>
        <svg
          width={width}
          height={height}
          className="block overflow-visible"
          role="img"
          aria-label={`Traffic chart — upload ${formatSpeed(upSpeed)}, download ${formatSpeed(downSpeed)}`}
        >
          <defs>
            <linearGradient id={`${gradientId}-down`} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="hsl(var(--c-primary) / 0.30)" />
              <stop offset="100%" stopColor="hsl(var(--c-primary) / 0.02)" />
            </linearGradient>
            <linearGradient id={`${gradientId}-up`} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="hsl(var(--c-success) / 0.26)" />
              <stop offset="100%" stopColor="hsl(var(--c-success) / 0.02)" />
            </linearGradient>
          </defs>

          {/* gridlines + y-axis labels */}
          {Array.from({ length: GRID_ROWS + 1 }, (_, row) => {
            const ratio = row / GRID_ROWS;
            const y = PAD.top + plotHeight * ratio;
            const value = maxValue * (1 - ratio);
            return (
              <g key={`grid-${row}`}>
                <line
                  x1={PAD.left}
                  x2={PAD.left + plotWidth}
                  y1={y}
                  y2={y}
                  stroke="hsl(var(--c-border))"
                  strokeWidth={1}
                  strokeDasharray={row === GRID_ROWS ? undefined : '3 4'}
                  opacity={row === GRID_ROWS ? 0.9 : 0.65}
                />
                <text
                  x={PAD.left - 8}
                  y={y + 3.5}
                  textAnchor="end"
                  fontSize={9.5}
                  fill="hsl(var(--c-text-3))"
                  className="font-mono"
                >
                  {formatBytes(value, 0)}
                </text>
              </g>
            );
          })}

          {/* series — download painted first so upload stays legible on top */}
          {hasData && (
            <>
              <path d={downloadArea} fill={`url(#${gradientId}-down)`} />
              <path
                d={downloadLine}
                fill="none"
                stroke="hsl(var(--c-primary))"
                strokeWidth={1.9}
                strokeLinecap="round"
                strokeLinejoin="round"
              />
              <path d={uploadArea} fill={`url(#${gradientId}-up)`} />
              <path
                d={uploadLine}
                fill="none"
                stroke="hsl(var(--c-success))"
                strokeWidth={1.6}
                strokeLinecap="round"
                strokeLinejoin="round"
              />
            </>
          )}

          {/* head markers on the newest sample */}
          {hasData && (
            <>
              <circle
                cx={PAD.left + plotWidth}
                cy={baseY - clamp(downSpeed / maxValue, 0, 1) * plotHeight}
                r={2.6}
                fill="hsl(var(--c-primary))"
              />
              <circle
                cx={PAD.left + plotWidth}
                cy={baseY - clamp(upSpeed / maxValue, 0, 1) * plotHeight}
                r={2.2}
                fill="hsl(var(--c-success))"
              />
            </>
          )}

          {/* x-axis baseline */}
          <line
            x1={PAD.left}
            x2={PAD.left + plotWidth}
            y1={baseY}
            y2={baseY}
            stroke="hsl(var(--c-border-strong))"
            strokeWidth={1}
          />
        </svg>

        {!hasData && (
          <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-1 pl-8">
            <span className="text-xs font-medium text-muted-foreground">{t('traffic.empty')}</span>
            <span className="text-[11px] text-muted-foreground/80">
              {running ? t('traffic.sampling') : t('traffic.emptyHint')}
            </span>
          </div>
        )}
      </div>

      {/* --------------------------------------------------------- footer */}
      <div className="mt-2 flex flex-wrap items-center gap-x-5 gap-y-1 border-t border-border/70 pt-2 text-[11px] text-muted-foreground">
        <span className="flex items-center gap-1.5">
          <span className="size-1.5 rounded-full bg-success" />
          {t('traffic.upTotal')}
          <span className="font-mono tabular-nums text-foreground/80">{formatBytes(upTotal)}</span>
        </span>
        <span className="flex items-center gap-1.5">
          <span className="size-1.5 rounded-full bg-primary" />
          {t('traffic.downTotal')}
          <span className="font-mono tabular-nums text-foreground/80">{formatBytes(downTotal)}</span>
        </span>
        <span className="ml-auto font-mono tabular-nums">
          {t('traffic.total')} <span className="text-foreground/80">{formatBytes(total)}</span>
        </span>
      </div>
    </div>
  );
}

export default TrafficChart;
