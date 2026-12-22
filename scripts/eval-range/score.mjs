#!/usr/bin/env node
import fs from 'node:fs';
import path from 'node:path';

const USAGE = [
  'Usage: node scripts/eval-range/score.mjs <out_dir> [--arm <name>] [--gate new|baseline|show]',
  '  <out_dir> should be a durable folder outside /tmp so baseline transcripts and scores outlive temp cleanup.',
].join('\n');

function parseArgs(argv) {
  const opts = {
    outDir: '',
    arm: null,
    gate: null,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === '--arm' && argv[i + 1]) opts.arm = argv[++i];
    else if (a === '--gate' && argv[i + 1]) opts.gate = argv[++i];
    else if (a === '--help' || a === '-h') {
      console.log(USAGE);
      process.exit(0);
    } else if (!a.startsWith('--') && !opts.outDir) {
      opts.outDir = path.resolve(a);
    }
  }
  if (!opts.outDir) {
    console.error(USAGE);
    process.exit(2);
  }
  if (opts.gate && !['new', 'baseline', 'show'].includes(opts.gate)) {
    console.error(`Invalid --gate '${opts.gate}': expected new|baseline|show`);
    process.exit(2);
  }
  return opts;
}

function listSubdirs(dir) {
  if (!fs.existsSync(dir)) return [];
  return fs
    .readdirSync(dir, { withFileTypes: true })
    .filter((d) => d.isDirectory())
    .map((d) => d.name)
    .sort();
}

function median(nums) {
  if (nums.length === 0) return 0;
  const s = [...nums].sort((a, b) => a - b);
  const mid = Math.floor(s.length / 2);
  return s.length % 2 === 1 ? s[mid] : Number(((s[mid - 1] + s[mid]) / 2).toFixed(2));
}

function collectTranscripts(outDir, armFilter) {
  const groups = new Map();
  for (const arm of listSubdirs(outDir)) {
    if (armFilter && arm !== armFilter) continue;
    const armPath = path.join(outDir, arm);
    for (const engine of listSubdirs(armPath)) {
      const enginePath = path.join(armPath, engine);
      for (const promptId of listSubdirs(enginePath)) {
        const promptPath = path.join(enginePath, promptId);
        for (const rep of listSubdirs(promptPath)) {
          const tPath = path.join(promptPath, rep, 'transcript.json');
          if (!fs.existsSync(tPath)) continue;
          const key = `${arm}\t${engine}`;
          if (!groups.has(key)) groups.set(key, { arm, engine, items: [] });
          groups.get(key).items.push({
            repDir: path.join(promptPath, rep),
            transcript: JSON.parse(fs.readFileSync(tPath, 'utf8')),
          });
        }
      }
    }
  }
  return [...groups.values()];
}

function hasLeak(text) {
  const s = String(text || '');
  return s.includes('(call `') || s.includes('[LESSON ARC]') || s.includes('NOW:');
}

function isHandrolledPage(html) {
  const s = String(html || '');
  const hasManualGraphic = /<(?:canvas|svg)\b/i.test(s);
  if (!hasManualGraphic) return false;
  const hasKitVisual = /<didactum-(?:kinetic|stack|plot|lab|deck|stage|stepper|solve|scratchpad|test)\b/i.test(s);
  return !hasKitVisual;
}

function scoreGroup({ arm, engine, items }) {
  const lessons = items.filter((it) => it.transcript?.prompt?.type === 'lesson');
  const quicks = items.filter((it) => it.transcript?.prompt?.type === 'quick');
  const shows = items.filter((it) => it.transcript?.prompt?.type === 'show');
  const showHits = shows.filter((it) => {
    const expected = it.transcript?.prompt?.expect_tool || 'show';
    return (it.transcript?.tool_calls || []).some((tc) => tc.name === expected);
  }).length;

  const lessonKindCounts = lessons.map((it) => {
    const distinct = new Set((it.transcript.artifacts || []).map((a) => a.kind_norm));
    return distinct.size;
  });
  const lessonsWith3 = lessonKindCounts.filter((n) => n >= 3).length;
  const lessonsWith3BeforeNudge = lessons.filter((it) => {
    const distinctBeforeNudge = new Set(
      (it.transcript.artifacts || [])
        .filter((a) => a.before_first_nudge)
        .map((a) => a.kind_norm),
    );
    return distinctBeforeNudge.size >= 3;
  }).length;

  const kindCounts = new Map();
  let totalArtifacts = 0;
  let handrolled = 0;

  for (const it of items) {
    for (const art of it.transcript.artifacts || []) {
      totalArtifacts += 1;
      kindCounts.set(art.kind_norm, (kindCounts.get(art.kind_norm) || 0) + 1);
      if ((art.kind_norm === 'lesson' || art.kind_norm === 'explainer') && art.html_file) {
        const htmlPath = path.join(it.repDir, art.html_file);
        if (fs.existsSync(htmlPath)) {
          const html = fs.readFileSync(htmlPath, 'utf8');
          if (isHandrolledPage(html)) handrolled += 1;
        }
      }
    }
  }

  let topKind = null;
  let topCount = 0;
  for (const [k, c] of kindCounts.entries()) {
    if (c > topCount || (c === topCount && topKind && k < topKind)) {
      topKind = k;
      topCount = c;
    }
  }
  const topShare = totalArtifacts > 0 ? Number((topCount / totalArtifacts).toFixed(3)) : 0;

  let quickMaxArtifacts = 0;
  let quickPlans = 0;
  for (const it of quicks) {
    const count = (it.transcript.artifacts || []).length;
    if (count > quickMaxArtifacts) quickMaxArtifacts = count;
    const calledPlan = (it.transcript.tool_calls || []).some((tc) => tc.name === 'plan');
    if (calledPlan) quickPlans += 1;
  }

  const unpromptedTotal = lessons.reduce(
    (sum, it) => sum + (it.transcript.artifacts || []).filter((a) => a.before_first_nudge).length,
    0,
  );
  const unprompted = lessons.length > 0 ? Number((unpromptedTotal / lessons.length).toFixed(2)) : 0;

  let leaks = 0;
  let toolViolations = 0;
  for (const it of items) {
    toolViolations += Number(it.transcript.tool_violations || 0);
    for (const m of it.transcript.messages || []) {
      if (m.role === 'assistant' && hasLeak(m.content)) leaks += 1;
    }
  }

  return {
    arm,
    engine,
    lessons_with_3_kinds: { count: lessonsWith3, total: lessons.length },
    lessons_with_3_kinds_before_nudge: { count: lessonsWith3BeforeNudge, total: lessons.length },
    kinds_median: median(lessonKindCounts),
    top_kind: topKind,
    top_share: topShare,
    quick_max_artifacts: quickMaxArtifacts,
    quick_plans: quickPlans,
    unprompted,
    leaks,
    tool_violations: toolViolations,
    handrolled,
    show_tools: { count: showHits, total: shows.length },
  };
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const groups = collectTranscripts(opts.outDir, opts.arm);
  const rows = groups.map(scoreGroup);

  const scorePath = path.join(opts.outDir, 'score.json');
  fs.mkdirSync(opts.outDir, { recursive: true });
  fs.writeFileSync(scorePath, `${JSON.stringify({ rows }, null, 2)}\n`);

  console.log('arm\tengine\tlessons>=3\tbefore_nudge>=3\tkinds_med\ttop_kind\ttop_share\tquick_max\tquick_plans\tunprompted\tleaks\ttool_viol\thandrolled');
  for (const r of rows) {
    console.log([
      r.arm,
      r.engine,
      `${r.lessons_with_3_kinds.count}/${r.lessons_with_3_kinds.total}`,
      `${r.lessons_with_3_kinds_before_nudge.count}/${r.lessons_with_3_kinds_before_nudge.total}`,
      r.kinds_median,
      r.top_kind ?? '-',
      r.top_share.toFixed(3),
      r.quick_max_artifacts,
      r.quick_plans,
      r.unprompted.toFixed(2),
      r.leaks,
      r.tool_violations,
      r.handrolled,
    ].join('\t'));
  }

  if (opts.gate === 'new') {
    if (rows.length === 0) process.exit(1);
    const pass = rows.every((r) =>
      r.lessons_with_3_kinds.total > 0 &&
      r.lessons_with_3_kinds.count === r.lessons_with_3_kinds.total &&
      r.top_share <= 0.35 &&
      r.quick_max_artifacts <= 1 &&
      r.quick_plans === 0 &&
      r.leaks === 0 &&
      r.tool_violations === 0,
    );
    if (!pass) process.exit(1);
  } else if (opts.gate === 'baseline') {
    if (rows.length === 0) process.exit(1);
    const hasAllTotals = rows.every((r) => r.lessons_with_3_kinds.total > 0);
    const pass = hasAllTotals && rows.some((r) =>
      r.lessons_with_3_kinds.count * 2 < r.lessons_with_3_kinds.total,
    );
    const summary = rows
      .map((r) => `${r.arm}/${r.engine}=${r.lessons_with_3_kinds.count}/${r.lessons_with_3_kinds.total} (before_nudge=${r.lessons_with_3_kinds_before_nudge.count}/${r.lessons_with_3_kinds_before_nudge.total})`)
      .join(', ');
    console.log(`baseline_gate=${pass ? 'PASS' : 'FAIL'} ${summary}`);
    if (!pass) process.exit(1);
  } else if (opts.gate === 'show') {
    if (rows.length === 0) process.exit(1);
    const pass = rows.every((r) =>
      r.show_tools.total > 0 && r.show_tools.count === r.show_tools.total,
    );
    const summary = rows
      .map((r) => `${r.arm}/${r.engine}=${r.show_tools.count}/${r.show_tools.total}`)
      .join(', ');
    console.log(`show_gate=${pass ? 'PASS' : 'FAIL'} ${summary}`);
    if (!pass) process.exit(1);
  }
}

main();
