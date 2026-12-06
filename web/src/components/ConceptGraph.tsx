import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type MessageKey, t } from '../i18n';
import { percent } from '../lib/format';
import { layoutGraph, type Point } from '../lib/graph';
import type { ConceptGraph as Graph, LinkRelation } from '../types';
import { IconButton, EmptyState } from './ui';
import { subjectColor } from './NavRail';

const RELATIONS: [LinkRelation, MessageKey][] = [
  ['prerequisite', 'graph.prerequisite'],
  ['next_step', 'graph.nextStep'],
  ['related', 'graph.related'],
  ['deep_dive', 'graph.deepDive'],
];

const RADIUS = 20;

/** Trims a link so its arrowhead stops at the node's edge. */
function segment(a: Point, b: Point) {
  const length = Math.hypot(b.x - a.x, b.y - a.y) || 1;
  const ux = (b.x - a.x) / length;
  const uy = (b.y - a.y) / length;
  return { x1: a.x + ux * (RADIUS + 3), y1: a.y + uy * (RADIUS + 3), x2: b.x - ux * (RADIUS + 6), y2: b.y - uy * (RADIUS + 6) };
}

export function ConceptGraph(props: { revision: number; onOpen: (id: string) => void; tutorName: string }) {
  const [graph, setGraph] = useState<Graph | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [view, setView] = useState({ zoom: 1, x: 0, y: 0 });
  const [focus, setFocus] = useState<string | null>(null);
  const drag = useRef<{ x: number; y: number } | null>(null);

  useEffect(() => {
    let stale = false;
    setError(null);
    call<Graph>('list_concept_graph').then(
      (next) => {
        if (!stale) setGraph(next);
      },
      (reason) => {
        if (!stale) setError(errorText(reason));
      },
    );
    return () => {
      stale = true;
    };
  }, [props.revision]);

  const layout = useMemo(() => (graph ? layoutGraph(graph) : null), [graph]);

  const zoomBy = (factor: number) => setView((v) => ({ ...v, zoom: Math.min(4, Math.max(0.4, v.zoom * factor)) }));
  const resetView = () => setView({ zoom: 1, x: 0, y: 0 });

  const neighbours = new Set<string>();
  if (focus && graph) {
    neighbours.add(focus);
    for (const e of graph.edges) {
      if (e.sourceId === focus) neighbours.add(e.targetId);
      if (e.targetId === focus) neighbours.add(e.sourceId);
    }
  }
  const dim = (id: string) => focus !== null && !neighbours.has(id);

  const subjects = new Map<string, string>();
  for (const n of graph?.nodes ?? []) {
    subjects.set(n.subjectName ?? t('common.unfiled'), n.subjectColor ? subjectColor(n.subjectColor) : '#B9C5BC');
  }

  return (
    <section
      class="graph"
      aria-label={t('app.conceptGraph')}
      onKeyDown={(e) => {
        if (e.metaKey || e.ctrlKey || e.altKey) return;
        if (e.key === '+' || e.key === '=') {
          e.preventDefault();
          zoomBy(1.25);
        } else if (e.key === '-' || e.key === '_') {
          e.preventDefault();
          zoomBy(0.8);
        } else if (e.key === '0') {
          e.preventDefault();
          resetView();
        } else if (e.key === 'Escape' && focus !== null) {
          e.preventDefault();
          setFocus(null);
        }
      }}
    >
      <header class="library-title">
        <h1>{t('app.conceptGraph')}</h1>
        <div class="row">
          <IconButton icon="plus" label={t('graph.zoomIn')} onClick={() => zoomBy(1.25)} />
          <button type="button" class="button ghost small" onClick={() => zoomBy(0.8)} aria-label={t('graph.zoomOut')} title={t('graph.zoomOut')}>
            −
          </button>
          <button type="button" class="button ghost small" onClick={resetView} title={t('graph.fit')}>
            {t('graph.fit')}
          </button>
        </div>
      </header>

      {error ? (
        <EmptyState title={t('graph.loadFailed')}>
          <p>{error}</p>
        </EmptyState>
      ) : !graph || !layout ? (
        <div class="board-loading" role="status">
          {t('graph.drawing')}
        </div>
      ) : graph.nodes.length === 0 ? (
        <EmptyState title={t('graph.empty')}>
          <p>{t('graph.emptyHint', { tutor: props.tutorName })}</p>
        </EmptyState>
      ) : (
        <>
          <svg
            class="graph-canvas"
            viewBox={`0 0 ${layout.width} ${layout.height}`}
            onWheel={(e) => {
              e.preventDefault();
              zoomBy(Math.exp(-e.deltaY * 0.0015));
            }}
            onPointerDown={(e) => {
              if ((e.target as Element).closest('.node')) return;
              drag.current = { x: e.clientX, y: e.clientY };
              e.currentTarget.setPointerCapture(e.pointerId);
            }}
            onPointerMove={(e) => {
              const from = drag.current;
              if (!from) return;
              const box = e.currentTarget.getBoundingClientRect();
              const scale = Math.max(layout.width / box.width, layout.height / box.height);
              const dx = (e.clientX - from.x) * scale;
              const dy = (e.clientY - from.y) * scale;
              drag.current = { x: e.clientX, y: e.clientY };
              setView((v) => ({ ...v, x: v.x + dx, y: v.y + dy }));
            }}
            onPointerUp={() => (drag.current = null)}
            onPointerCancel={() => (drag.current = null)}
          >
            <defs>
              {(['prerequisite', 'next_step'] as const).map((relation) => (
                <marker key={relation} id={`arrow-${relation}`} viewBox="0 0 10 10" refX="8" refY="5" markerWidth="7" markerHeight="7" orient="auto">
                  <path class={`arrow arrow-${relation}`} d="M0 1 9 5 0 9z" />
                </marker>
              ))}
            </defs>
            <g
              transform={`translate(${view.x + (layout.width / 2) * (1 - view.zoom)} ${view.y + (layout.height / 2) * (1 - view.zoom)}) scale(${view.zoom})`}
            >
              {graph.edges.map((edge) => {
                const a = layout.points.get(edge.sourceId);
                const b = layout.points.get(edge.targetId);
                if (!a || !b) return null;
                const directed = edge.relation === 'prerequisite' || edge.relation === 'next_step';
                return (
                  <line
                    key={`${edge.sourceId}-${edge.targetId}-${edge.relation}`}
                    class={`edge edge-${edge.relation} ${dim(edge.sourceId) || dim(edge.targetId) ? 'dim' : ''}`}
                    {...segment(a, b)}
                    marker-end={directed ? `url(#arrow-${edge.relation})` : undefined}
                  />
                );
              })}
              {graph.nodes.map((node) => {
                const p = layout.points.get(node.id)!;
                const color = node.subjectColor ? subjectColor(node.subjectColor) : '#B9C5BC';
                const label = t('graph.node', {
                  title: node.title,
                  subject: node.subjectName ?? t('common.unfiled'),
                  value: percent(node.masteryScore),
                });
                return (
                  <g
                    key={node.id}
                    class={`node ${dim(node.id) ? 'dim' : ''}`}
                    transform={`translate(${p.x} ${p.y})`}
                    tabIndex={0}
                    role="button"
                    aria-label={label}
                    onClick={() => props.onOpen(node.id)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        props.onOpen(node.id);
                      }
                    }}
                    onMouseEnter={() => setFocus(node.id)}
                    onMouseLeave={() => setFocus(null)}
                    onFocus={() => setFocus(node.id)}
                    onBlur={() => setFocus(null)}
                  >
                    <title>{label}</title>
                    <circle class="node-body" r={RADIUS} style={{ stroke: color }} />
                    <circle class="node-fill" r={(RADIUS - 4) * Math.sqrt(node.masteryScore || 0)} style={{ fill: color }} />
                    <text y={RADIUS + 16} text-anchor="middle">
                      {node.title.length > 28 ? `${node.title.slice(0, 27)}…` : node.title}
                    </text>
                  </g>
                );
              })}
            </g>
          </svg>
          <footer class="legend">
            {[...subjects].map(([name, color]) => (
              <span key={name} class="subject-pill">
                <span class="dot" style={{ background: color }} />
                {name}
              </span>
            ))}
            <span class="legend-gap" />
            {RELATIONS.map(([relation, label]) => (
              <span key={relation} class="legend-line">
                <svg width="26" height="8" aria-hidden="true">
                  <line class={`edge edge-${relation}`} x1="1" y1="4" x2="25" y2="4" />
                </svg>
                {t(label)}
              </span>
            ))}
            <span class="legend-note">{t('graph.legend')}</span>
          </footer>
        </>
      )}
    </section>
  );
}
