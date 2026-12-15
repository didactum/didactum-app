import { t } from '../i18n';
import type { LiveTurn } from '../lib/stream';
import { Icon, type IconName } from './Icons';

export interface StageCraftingState {
  phase: 'thinking' | 'building' | 'patching';
  toolName?: string;
  targetTitle?: string;
}

const BUILD_TOOLS = new Set([
  'create_explainer',
  'create_slideshow',
  'create_quiz',
  'create_flashcards',
]);
const PATCH_TOOLS = new Set(['patch_explainer']);
const SKILL_TOOL = 'load_skill';

const CREATION_VERB_RE =
  /\b(?:build|create|generate|craft|design|compose|produce|put\s+together|make\s+(?!sure\b|sense\b|it\s+(?:clear|simpler|easier)\b)|turn\b.{0,48}\binto|write\s+(?:a|an|me)\b|explain\b.{0,64}\bwith\s+(?:an?\s+)?interactive)\b/i;

const CREATION_ARTIFACT_RE =
  /\b(?:lessons?|slide\s*decks?|slideshows?|slides|decks?|animations?|animated\s+(?:visual|diagram|explainer|lesson|demo|model)|quizzes|quiz|flashcards?|labs?|simulations?|simulators?|visualizers?|visualisers?|explainers?|cheatsheets?|cheat\s*sheets?|interactive\s+(?:demo|guide|diagram|module|model|walkthrough|board|canvas|tool|app))\b/i;

/** Returns true when a learner prompt explicitly asks to build/create a visual study artifact. */
export function hasCreationIntent(text: string): boolean {
  const trimmed = text.trim();
  if (!trimmed) return false;
  return CREATION_VERB_RE.test(trimmed) && CREATION_ARTIFACT_RE.test(trimmed);
}

/**
 * Derives whether the right-hand viewing pane should show a live crafting state for the active
 * streaming turn. Never activates for plain chat turns that have no creation tool and no creation intent.
 */
export function deriveStageCrafting(params: {
  turn: LiveTurn | undefined;
  latestUserPrompt?: string;
  hasOpenTarget: boolean;
  targetTitle?: string;
}): StageCraftingState | null {
  const { turn, latestUserPrompt, hasOpenTarget, targetTitle } = params;
  if (!turn || turn.status !== 'streaming') return null;

  const withTitle = (state: StageCraftingState): StageCraftingState =>
    targetTitle ? { ...state, targetTitle } : state;

  // 1. Check currently running creation/editing/skill tools (newest first).
  for (let i = turn.tools.length - 1; i >= 0; i--) {
    const tool = turn.tools[i]!;
    if (!tool.running) continue;
    if (PATCH_TOOLS.has(tool.name)) {
      return withTitle({ phase: 'patching', toolName: tool.name });
    }
    if (BUILD_TOOLS.has(tool.name)) {
      return withTitle({ phase: 'building', toolName: tool.name });
    }
    if (tool.name === SKILL_TOOL) {
      return withTitle({ phase: 'thinking', toolName: tool.name });
    }
  }

  // 2. If `load_skill` already ran and no build/patch tool has finished after it, stay alive while streaming the build.
  let lastSkillIndex = -1;
  for (let i = turn.tools.length - 1; i >= 0; i--) {
    if (turn.tools[i]!.name === SKILL_TOOL) {
      lastSkillIndex = i;
      break;
    }
  }
  if (lastSkillIndex >= 0) {
    const builtAfterSkill = turn.tools
      .slice(lastSkillIndex + 1)
      .some((tool) => !tool.running && (BUILD_TOOLS.has(tool.name) || PATCH_TOOLS.has(tool.name)));
    if (!builtAfterSkill) {
      return withTitle({ phase: 'building', toolName: SKILL_TOOL });
    }
  }

  // 3. Early creation intent before the first tool call starts (only when viewing the library).
  if (!hasOpenTarget) {
    const alreadyBuilt = turn.tools.some(
      (tool) => !tool.running && (BUILD_TOOLS.has(tool.name) || PATCH_TOOLS.has(tool.name)),
    );
    if (!alreadyBuilt && latestUserPrompt && hasCreationIntent(latestUserPrompt)) {
      return { phase: 'thinking' };
    }
  }

  return null;
}

function craftingMessage(crafting: StageCraftingState, mode: 'stage' | 'pill'): string {
  if (crafting.phase === 'patching' || crafting.toolName === 'patch_explainer') {
    return crafting.targetTitle
      ? t('stage.crafting.patchingTitle', { title: crafting.targetTitle })
      : t('stage.crafting.patching');
  }
  if (crafting.toolName === 'create_slideshow') return t('stage.crafting.slideshow');
  if (crafting.toolName === 'create_quiz') return t('stage.crafting.quiz');
  if (crafting.toolName === 'create_flashcards') return t('stage.crafting.flashcards');
  if (crafting.toolName === 'create_explainer') {
    return mode === 'pill' ? t('stage.crafting.newLesson') : t('stage.crafting.lesson');
  }
  if (crafting.toolName === 'load_skill') {
    if (crafting.phase === 'building') {
      return mode === 'pill' ? t('stage.crafting.newLesson') : t('stage.crafting.lesson');
    }
    return t('stage.crafting.skill');
  }
  if (crafting.phase === 'building') {
    return mode === 'pill' ? t('stage.crafting.newLesson') : t('stage.crafting.lesson');
  }
  return t('stage.crafting.thinking');
}

function craftingIcon(toolName?: string): IconName {
  if (toolName === 'create_quiz') return 'quiz';
  if (toolName === 'create_flashcards') return 'flashcards';
  if (toolName === 'create_slideshow') return 'lesson';
  if (toolName === 'create_explainer') return 'explainer';
  return 'spark';
}

interface CraftingStep {
  id: string;
  label: string;
  status: 'done' | 'active' | 'pending';
}

function craftingSteps(crafting: StageCraftingState, message: string): CraftingStep[] {
  if (crafting.phase === 'patching') {
    return [{ id: 'patching', label: message, status: 'active' }];
  }
  const buildLabel =
    crafting.toolName && crafting.toolName !== SKILL_TOOL ? message : t('stage.crafting.lesson');
  const thinkingDone = Boolean(crafting.toolName) || crafting.phase === 'building';
  const skillActive = crafting.toolName === SKILL_TOOL && crafting.phase === 'thinking';
  const buildingActive = crafting.phase === 'building';
  return [
    {
      id: 'thinking',
      label: t('stage.crafting.thinking'),
      status: thinkingDone ? 'done' : 'active',
    },
    {
      id: 'skill',
      label: t('stage.crafting.skill'),
      status: buildingActive ? 'done' : skillActive ? 'active' : 'pending',
    },
    {
      id: 'building',
      label: buildLabel,
      status: buildingActive ? 'active' : 'pending',
    },
  ];
}

export interface StageCraftingOverlayProps {
  mode: 'stage' | 'pill';
  crafting: StageCraftingState;
  tutorName: string;
  onBrowseLibrary?: () => void;
}

export function StageCraftingOverlay(props: StageCraftingOverlayProps) {
  const { mode, crafting, tutorName, onBrowseLibrary } = props;
  const message = craftingMessage(crafting, mode);

  if (mode === 'pill') {
    return (
      <div class="stage-crafting-pill-wrap" aria-live="polite">
        <div
          class="stage-crafting-pill"
          role="status"
          data-testid="stage-crafting-pill"
          data-phase={crafting.phase}
        >
          <span class="stage-crafting-dot" aria-hidden="true" />
          <span class="ellipsis" dir="auto">
            {message}
          </span>
        </div>
      </div>
    );
  }

  const steps = craftingSteps(crafting, message);

  return (
    <section
      class="stage stage-crafting"
      aria-label={t('stage.crafting.label')}
      data-testid="stage-crafting-stage"
      data-phase={crafting.phase}
    >
      <header class="stage-head">
        <div class="crumbs">
          <h1 class="ellipsis" dir="auto">
            {t('stage.crafting.label')}
          </h1>
        </div>
        {onBrowseLibrary && (
          <div class="stage-actions">
            <button
              type="button"
              class="button ghost small"
              data-action="back-to-library"
              onClick={onBrowseLibrary}
            >
              <Icon name="library" size={14} />
              <span>{t('stage.crafting.backToLibrary')}</span>
            </button>
          </div>
        )}
      </header>

      <div class="board">
        <div class="crafting-canvas" role="status" aria-live="polite">
          <div class="crafting-card">
            <div class="crafting-card-head">
              <span class="crafting-badge" aria-hidden="true">
                <Icon name={craftingIcon(crafting.toolName)} size={18} />
              </span>
              <div class="crafting-heading">
                <h2 class="crafting-title" dir="auto">
                  {message}
                </h2>
                <p class="crafting-sub">{t('stage.crafting.subtitle', { tutor: tutorName })}</p>
              </div>
            </div>
            <div class="progress indeterminate crafting-progress" aria-hidden="true">
              <span />
            </div>
            <ol class="crafting-phases">
              {steps.map((step) => (
                <li
                  key={step.id}
                  class={`crafting-phase is-${step.status}`}
                  data-step={step.id}
                  data-status={step.status}
                >
                  <span class="crafting-phase-mark" aria-hidden="true">
                    {step.status === 'done' ? <Icon name="check" size={12} /> : <span class="crafting-phase-dot" />}
                  </span>
                  <span class="crafting-phase-label" dir="auto">
                    {step.label}
                  </span>
                </li>
              ))}
            </ol>
            {onBrowseLibrary && (
              <button
                type="button"
                class="button ghost small crafting-quiet-action"
                onClick={onBrowseLibrary}
              >
                {t('stage.crafting.backToLibrary')}
              </button>
            )}
          </div>
        </div>
      </div>
    </section>
  );
}
