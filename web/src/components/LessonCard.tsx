// The lesson a build makes, in chat: its progress while it is written, then the way in.
import { useEffect, useState } from 'preact/hooks';
import { call } from '../api';
import type { LessonBuilds } from '../hooks/useLessonBuilds';
import { t, tn } from '../i18n';
import type { ExplainerDetail, LessonBuild, TrailEntry } from '../types';
import { CraftProgress, craftStep, craftStepLabel } from './CraftingCanvas';
import { hasIcon, Icon } from './Icons';
import { subjectColor } from './NavRail';

/** One outer node through every state, so it updates in place. */
export function LessonCard({
  build,
  entry,
  builds,
  onStage,
  onOpen,
}: {
  build: LessonBuild;
  entry?: TrailEntry;
  builds: LessonBuilds;
  /** This lesson is what the Stage shows. */
  onStage: boolean;
  onOpen: (id: string, version?: number) => void;
}) {
  const madeId = build.state === 'done' ? build.explainerId : null;
  const [detail, setDetail] = useState<ExplainerDetail | null>(null);
  useEffect(() => {
    if (!madeId) return;
    let stale = false;
    call<ExplainerDetail>('get_explainer', { idOrSlug: madeId }).then(
      (next) => !stale && next?.id === madeId && setDetail(next),
      () => {},
    );
    return () => void (stale = true);
  }, [madeId, build.version]);

  const icon = <Icon name={hasIcon(build.kind) ? build.kind : 'lesson'} size={18} />;
  const title = (
    <strong class="lesson-card-title" dir="auto">
      {detail?.title ?? build.title}
    </strong>
  );

  if (madeId) {
    const version = entry && entry.version !== entry.currentVersion ? entry.version : undefined;
    const about =
      build.kind === 'flashcards' && detail?.flashcards.length
        ? tn('count.card', detail.flashcards.length)
        : detail?.summary;
    return (
      <div class="lesson-card" data-build-id={build.id} data-state="done">
        <button type="button" class="lesson-card-open" onClick={() => onOpen(madeId, version)} aria-current={onStage || undefined}>
          <span class="lesson-card-icon" style={detail?.subjectColor ? { '--subject': subjectColor(detail.subjectColor) } : undefined}>
            {icon}
          </span>
          <span class="lesson-card-text">
            {title}
            {about && (
              <span class="lesson-card-about" dir="auto">
                {about}
              </span>
            )}
          </span>
          <span class="lesson-card-action">
            {t(onStage ? 'craft.onStage' : 'live.open')}
            {onStage && <Icon name="check" size={13} />}
          </span>
        </button>
      </div>
    );
  }

  const open = build.state === 'queued' || build.state === 'building' || build.state === 'saving';
  const step = craftStep(build);
  const behind = build.state === 'queued' && builds.running !== null;
  return (
    <div class="lesson-card" data-build-id={build.id} data-state={build.state}>
      <span class="lesson-card-icon">{build.state === 'failed' ? <Icon name="alert" size={18} /> : icon}</span>
      <span class="lesson-card-text">
        {open ? (
          <>
            {title}
            <span class="lesson-card-about">{behind ? t('craft.waiting') : craftStepLabel(step)}</span>
          </>
        ) : (
          <span dir="auto">{t(build.state === 'failed' ? 'build.failed' : 'build.cancelled', { title: build.title })}</span>
        )}
      </span>
      {(build.state === 'queued' || build.state === 'building') && (
        <button type="button" class="button ghost small" onClick={() => builds.cancel(build.id)}>
          {t('common.cancel')}
        </button>
      )}
      {build.state === 'failed' && build.retryable && (
        <button type="button" class="button small" onClick={() => builds.retry(build.id)}>
          {t('common.tryAgain')}
        </button>
      )}
      {open && !behind && <CraftProgress step={step} />}
    </div>
  );
}
