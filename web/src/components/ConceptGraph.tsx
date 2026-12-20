import type { MutableRef } from 'preact/hooks';
import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { type MessageKey, t, tn } from '../i18n';
import { coverageKey, useSyllabusCoverage } from '../lib/coverage';
import { percent } from '../lib/format';
import { layoutGraph, type Point } from '../lib/graph';
import type { ConceptGraph as Graph, LinkRelation, Misconception, SyllabusCoverage } from '../types';
import { Icon } from './Icons';
import { IconButton, EmptyState } from './ui';
import { subjectColor } from './NavRail';

const RELATIONS: [LinkRelation, MessageKey][] = [
  ['prerequisite', 'graph.prerequisite'],
  ['next_step', 'graph.nextStep'],
  ['related', 'graph.related'],
  ['deep_dive', 'graph.deepDive'],
];

const RADIUS = 20;
const UNCOVERED_PREFIX = 'syllabus:';
const MAX_UNCOVERED_PER_SUBJECT = 3;

/**
 * Adds each uncovered syllabus unit as an unstudied node linked from a covered lesson of the same
 * subject. A subject with no lessons on the map has nothing to link to and adds none.
 */
export function withUncoveredUnits(graph: Graph, coverage: SyllabusCoverage | null, limit = MAX_UNCOVERED_PER_SUBJECT): Graph {
  if (!coverage) return graph;
  const nodes = [...graph.nodes];
  const edges = [...graph.edges];
  for (const subject of coverage.subjects) {
    const key = coverageKey(subject.name);
    const anchor = graph.nodes
      .filter((n) => n.subjectName && coverageKey(n.subjectName) === key)
      .sort((a, b) => b.masteryScore - a.masteryScore || a.id.localeCompare(b.id))[0];
    if (!anchor) continue;
    for (const unit of subject.uncovered.slice(0, limit)) {
      const id = `${UNCOVERED_PREFIX}${key}:${coverageKey(unit)}`;
      nodes.push({
        ...anchor,
        id,
        slug: id,
        title: unit,
        summary: '',
        topicId: null,
        topicName: unit,
        masteryScore: 0,
        dueCards: 0,
        pinned: false,
        lastStudiedAt: null,
      });
      edges.push({ sourceId: anchor.id, targetId: id, targetSlug: id, targetTitle: unit, targetKind: anchor.kind, targetMastery: 0, relation: 'next_step' });
    }
  }
  return { nodes, edges };
}

const isUncovered = (id: string) => id.startsWith(UNCOVERED_PREFIX);

/**
 * Picks the single highest-leverage Frontier Node: `masteryScore < 0.7` whose prerequisite
 * parents are all `>= 0.7`, breaking ties by downstream unlock count; otherwise the
 * lowest-mastery connected node.
 */
export function pickFrontierNodeId(graph: Graph): string | null {
  if (graph.nodes.length === 0) return null;
  const byId = new Map(graph.nodes.map((n) => [n.id, n]));
  const prereqParents = new Map<string, string[]>();
  const outUnlock = new Map<string, number>();
  const connected = new Set<string>();

  for (const edge of graph.edges) {
    if (!byId.has(edge.sourceId) || !byId.has(edge.targetId)) continue;
    connected.add(edge.sourceId);
    connected.add(edge.targetId);
    const weight = edge.relation === 'prerequisite' || edge.relation === 'next_step' ? 2 : 1;
    outUnlock.set(edge.sourceId, (outUnlock.get(edge.sourceId) ?? 0) + weight);
    if (edge.relation === 'prerequisite') {
      prereqParents.set(edge.targetId, [...(prereqParents.get(edge.targetId) ?? []), edge.sourceId]);
    }
  }

  const frontier = graph.nodes.filter(
    (n) =>
      (n.masteryScore || 0) < 0.7 &&
      (prereqParents.get(n.id) ?? []).every((pid) => (byId.get(pid)?.masteryScore ?? 0) >= 0.7),
  );

  if (frontier.length > 0) {
    frontier.sort(
      (a, b) =>
        (outUnlock.get(b.id) ?? 0) - (outUnlock.get(a.id) ?? 0) ||
        Number(connected.has(b.id)) - Number(connected.has(a.id)) ||
        (b.dueCards ?? 0) - (a.dueCards ?? 0) ||
        (a.masteryScore || 0) - (b.masteryScore || 0) ||
        a.createdAt - b.createdAt ||
        a.id.localeCompare(b.id),
    );
    return frontier[0]!.id;
  }

  const connectedNodes = graph.nodes.filter((n) => connected.has(n.id));
  if (connectedNodes.length === 0) return null;
  connectedNodes.sort(
    (a, b) =>
      (a.masteryScore || 0) - (b.masteryScore || 0) ||
      (outUnlock.get(b.id) ?? 0) - (outUnlock.get(a.id) ?? 0) ||
      (b.dueCards ?? 0) - (a.dueCards ?? 0) ||
      a.createdAt - b.createdAt ||
      a.id.localeCompare(b.id),
  );
  return connectedNodes[0]!.id;
}

/** Trims a link so its arrowhead stops at the node's edge. */
function segment(a: Point, b: Point) {
  const length = Math.hypot(b.x - a.x, b.y - a.y) || 1;
  const ux = (b.x - a.x) / length;
  const uy = (b.y - a.y) / length;
  return { x1: a.x + ux * (RADIUS + 3), y1: a.y + uy * (RADIUS + 3), x2: b.x - ux * (RADIUS + 6), y2: b.y - uy * (RADIUS + 6) };
}

/** Where the learner was on the map, so coming back from a lesson lands on the same node. */
export interface GraphMemory {
  selected: string | null;
  view: { zoom: number; x: number; y: number };
}

export function ConceptGraph(props: {
  revision: number;
  /** Narrows the map to one subject, in step with the rail. */
  subjectId?: string;
  subjectName?: string;
  onClearSubject?: () => void;
  onOpenLibrary?: () => void;
  onOpen: (id: string) => void;
  onAskTutor?: (node: { id: string; title: string }) => void;
  /** Starts a lesson on a syllabus unit with nothing studied yet. */
  onStudyUnit?: (prompt: string) => void;
  /** An empty map offers the first lesson. */
  onStartLesson?: () => void;
  /** Review one lesson's due cards, or with `trap`, open its Trap Check. */
  onReview?: (explainerId: string, trap?: number) => void;
  memory?: MutableRef<GraphMemory | null>;
  tutorName: string;
}) {
  const [full, setGraph] = useState<Graph | null>(null);
  const [selected, setSelected] = useState<string | null>(props.memory?.current?.selected ?? null);
  const coverage = useSyllabusCoverage(props.revision);
  const graph = useMemo<Graph | null>(() => {
    if (!full) return full;
    let base = full;
    if (props.subjectId) {
      const nodes = full.nodes.filter((n) => n.subjectId === props.subjectId);
      const ids = new Set(nodes.map((n) => n.id));
      base = { nodes, edges: full.edges.filter((e) => ids.has(e.sourceId) && ids.has(e.targetId)) };
    }
    return withUncoveredUnits(base, coverage, props.subjectId ? 8 : MAX_UNCOVERED_PER_SUBJECT);
  }, [full, props.subjectId, coverage]);
  const [error, setError] = useState<string | null>(null);
  const [view, setView] = useState(props.memory?.current?.view ?? { zoom: 1, x: 0, y: 0 });
  useEffect(() => {
    if (props.memory) props.memory.current = { selected, view };
  }, [props.memory, selected, view]);
  const [focus, setFocus] = useState<string | null>(null);
  const drag = useRef<{ x: number; y: number } | null>(null);
  const userClearedRef = useRef(false);

  useEffect(() => {
    userClearedRef.current = false;
  }, [props.subjectId]);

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

  const [gap, setGap] = useState<{ explainerId: string; title: string } | null>(null);
  useEffect(() => {
    let stale = false;
    setGap(null);
    if (!selected || isUncovered(selected)) return;
    call<{ explainerId: string; title: string } | null>('weakest_prerequisite', { explainerId: selected }).then(
      (weak) => !stale && setGap(weak),
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [selected, props.revision]);

  const [traps, setTraps] = useState(0);
  useEffect(() => {
    let stale = false;
    setTraps(0);
    if (!selected || isUncovered(selected)) return;
    call<Misconception[]>('list_open_misconceptions', { explainerId: selected }).then(
      (list) => !stale && setTraps(Array.isArray(list) ? list.length : 0),
      () => {},
    );
    return () => {
      stale = true;
    };
  }, [selected, props.revision]);

  const selectedNode = graph?.nodes.find((n) => n.id === selected) ?? null;
  const layout = useMemo(() => (graph ? layoutGraph(graph) : null), [graph]);
  const frontierId = useMemo(
    () =>
      graph
        ? pickFrontierNodeId({
            nodes: graph.nodes.filter((n) => !isUncovered(n.id)),
            edges: graph.edges.filter((e) => !isUncovered(e.targetId)),
          })
        : null,
    [graph],
  );
  const frontierNode = graph?.nodes.find((n) => n.id === frontierId) ?? null;
  const subjectLabel =
    props.subjectId ? (props.subjectName ?? graph?.nodes.find((n) => n.subjectId === props.subjectId)?.subjectName) : undefined;

  useEffect(() => {
    if (!graph) return;
    if (selected !== null && !graph.nodes.some((n) => n.id === selected)) {
      setSelected(frontierId ?? null);
      return;
    }
    if (selected === null && !userClearedRef.current && frontierId) {
      setSelected(frontierId);
    }
  }, [graph, selected, frontierId]);

  const studyPrompt = (node: { title: string; subjectName?: string | null }) =>
    t('app.teachTopic', { topic: node.title, subject: node.subjectName ?? t('common.unfiled') });
  const openNode = (node: { id: string; title: string; subjectName?: string | null }) => {
    if (isUncovered(node.id)) props.onStudyUnit?.(studyPrompt(node));
    else props.onOpen(node.id);
  };

  const zoomBy = (factor: number) => setView((v) => ({ ...v, zoom: Math.min(4, Math.max(0.4, v.zoom * factor)) }));
  const resetView = () => {
    setFocus(null);
    setView({ zoom: 1, x: 0, y: 0 });
  };
  const focusNode = (id: string) => {
    const p = layout?.points.get(id);
    if (!p || !layout) return;
    userClearedRef.current = false;
    setSelected(id);
    setFocus(id);
    setView((v) => ({
      zoom: v.zoom,
      x: layout.width / 2 - p.x * v.zoom - (layout.width / 2) * (1 - v.zoom),
      y: layout.height / 2 - p.y * v.zoom - (layout.height / 2) * (1 - v.zoom),
    }));
  };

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
        } else if (e.key === 'Escape' && (focus !== null || selected !== null)) {
          e.preventDefault();
          userClearedRef.current = true;
          setFocus(null);
          setSelected(null);
        }
      }}
    >
      <header class="library-head">
        {(props.subjectId || props.onOpenLibrary) && (
          <nav class="crumbs" aria-label={t('library.breadcrumb')}>
            {props.onOpenLibrary && (
              <button type="button" onClick={props.onOpenLibrary}>
                {t('nav.library')}
              </button>
            )}
            {props.onOpenLibrary && props.subjectId && props.onClearSubject && <Icon name="chevron" size={12} />}
            {props.subjectId && props.onClearSubject && (
              <button type="button" onClick={props.onClearSubject}>
                {t('graph.allSubjects')}
              </button>
            )}
          </nav>
        )}
        <div class="library-title">
          <h1>{subjectLabel ? `${t('app.conceptGraph')} · ${subjectLabel}` : t('app.conceptGraph')}</h1>
          <div class="row">
            {frontierNode && (
              <button
                type="button"
                class="button ghost small pulse-next"
                title={frontierNode.title}
                onClick={() => focusNode(frontierNode.id)}
              >
                {t('graph.focusFrontier', { title: frontierNode.title })}
              </button>
            )}
            <IconButton icon="plus" label={t('graph.zoomIn')} onClick={() => zoomBy(1.25)} />
            <button type="button" class="button ghost small" onClick={() => zoomBy(0.8)} aria-label={t('graph.zoomOut')} title={t('graph.zoomOut')}>
              −
            </button>
            <button type="button" class="button ghost small" onClick={resetView} title={t('graph.fit')}>
              {t('graph.fit')}
            </button>
          </div>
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
          {props.onStartLesson && (
            <button type="button" class="button primary" onClick={props.onStartLesson}>
              {t('library.ask', { tutor: props.tutorName })}
            </button>
          )}
        </EmptyState>
      ) : (
        <>
          <svg
            class="graph-canvas"
            viewBox={`0 0 ${layout.width} ${layout.height}`}
            onWheel={(e) => {
              e.preventDefault();
              const box = e.currentTarget.getBoundingClientRect();
              if (e.ctrlKey || e.metaKey) {
                const factor = Math.exp(-e.deltaY * 0.006);
                setView((v) => {
                  const nextZoom = Math.min(4, Math.max(0.4, v.zoom * factor));
                  if (box.width <= 0 || box.height <= 0) {
                    return { ...v, zoom: nextZoom };
                  }
                  const scale = Math.max(layout.width / box.width, layout.height / box.height);
                  const offsetX = (layout.width - box.width * scale) / 2;
                  const offsetY = (layout.height - box.height * scale) / 2;
                  const px = (e.clientX - box.left) * scale + offsetX;
                  const py = (e.clientY - box.top) * scale + offsetY;
                  const cx = layout.width / 2;
                  const cy = layout.height / 2;
                  const ratio = nextZoom / v.zoom;
                  return {
                    zoom: nextZoom,
                    x: v.x + (px - cx - v.x) * (1 - ratio),
                    y: v.y + (py - cy - v.y) * (1 - ratio),
                  };
                });
                return;
              }
              const scale =
                box.width > 0 && box.height > 0 ? Math.max(layout.width / box.width, layout.height / box.height) : 1;
              setView((v) => ({
                ...v,
                x: v.x - e.deltaX * scale,
                y: v.y - e.deltaY * scale,
              }));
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
                const isFrontier = frontierId === node.id;
                return (
                  <g
                    key={node.id}
                    class={`node ${isUncovered(node.id) ? 'node-uncovered' : ''} ${isFrontier ? 'frontier' : ''} ${dim(node.id) ? 'dim' : ''}`}
                    data-frontier={isFrontier ? 'true' : undefined}
                    transform={`translate(${p.x} ${p.y})`}
                    tabIndex={0}
                    role="button"
                    aria-label={label}
                    onClick={() => {
                      userClearedRef.current = false;
                      setSelected(node.id);
                    }}
                    onDblClick={() => openNode(node)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        openNode(node);
                      }
                    }}
                    onMouseEnter={() => setFocus(node.id)}
                    onMouseLeave={() => setFocus(null)}
                    onFocus={() => {
                      setFocus(node.id);
                      setSelected(node.id);
                      const margin = RADIUS + 36;
                      setView((v) => {
                        const vx = p.x * v.zoom + v.x + (layout.width / 2) * (1 - v.zoom);
                        const vy = p.y * v.zoom + v.y + (layout.height / 2) * (1 - v.zoom);
                        let dx = 0;
                        let dy = 0;
                        if (vx < margin) dx = margin - vx;
                        else if (vx > layout.width - margin) dx = layout.width - margin - vx;
                        if (vy < margin) dy = margin - vy;
                        else if (vy > layout.height - margin) dy = layout.height - margin - vy;
                        return dx === 0 && dy === 0 ? v : { ...v, x: v.x + dx, y: v.y + dy };
                      });
                    }}
                    onBlur={() => setFocus(null)}
                  >
                    <title>{label}</title>
                    {isFrontier && <circle class="node-frontier" r={RADIUS + 5} style={{ stroke: 'var(--accent)' }} />}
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
          {selectedNode && (
            <div class="graph-selection" role="status">
              <span class="ellipsis" dir="auto">{selectedNode.title}</span>
              {!isUncovered(selectedNode.id) && (
                <span class="graph-mastery">{t('library.pulseMastery', { value: percent(selectedNode.masteryScore) })}</span>
              )}
              {props.onReview && !isUncovered(selectedNode.id) && selectedNode.dueCards > 0 && (
                <button type="button" class="link" onClick={() => props.onReview!(selectedNode.id)}>
                  {t('library.review', { cards: tn('count.card', selectedNode.dueCards) })}
                </button>
              )}
              {props.onReview && traps > 0 && (
                <button type="button" class="link" onClick={() => props.onReview!(selectedNode.id, Date.now())}>
                  {t('trap.open', { n: traps })}
                </button>
              )}
              {!isUncovered(selectedNode.id) && (
                <button type="button" class="link" onClick={() => props.onOpen(selectedNode.id)}>
                  {t('review.openSource')}
                </button>
              )}
              {gap && (
                <button type="button" class="link" onClick={() => props.onOpen(gap.explainerId)}>
                  {t('graph.backtrack', { title: gap.title })}
                </button>
              )}
              {props.onAskTutor && (
                <button type="button" class="link" onClick={() =>
                    isUncovered(selectedNode.id)
                      ? props.onStudyUnit?.(studyPrompt(selectedNode))
                      : props.onAskTutor?.(selectedNode)
                  }>
                  {t('graph.askTutor', { tutor: props.tutorName })}
                </button>
              )}
            </div>
          )}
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
          </footer>
        </>
      )}
    </section>
  );
}
