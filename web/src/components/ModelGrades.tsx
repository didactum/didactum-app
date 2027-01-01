// What a model trades: how capable it is against how fast it writes on this Mac.

import { PRODUCT } from '../brand.generated';
import { t } from '../i18n';
import { isServed } from '../lib/format';
import type { ModelCatalogItem } from '../types';

const LEVELS = [1, 2, 3, 4, 5];

function Grade({ name, level, detail }: { name: string; level: number; detail?: string }) {
  return (
    <span class="grade" role="img" aria-label={[t('grade.level', { name, n: level }), detail].filter(Boolean).join(', ')}>
      <span class="grade-name">{name}</span>
      <span class="grade-bar">
        {LEVELS.map((n) => (
          <i key={n} class={n <= level ? 'on' : undefined} />
        ))}
      </span>
    </span>
  );
}

/** Earned by a model that writes at the brand's threshold or above on this very Mac. */
export function FastBadge({ live = false, bare = false }: { live?: boolean; /** The exact speed stands beside it. */ bare?: boolean }) {
  return (
    <span class="fast-badge" data-live={live || undefined}>
      {PRODUCT.fastBadgeIcon ? (
        <span
          class="fast-badge-icon"
          style={{
            maskImage: `url("${PRODUCT.fastBadgeIcon}")`,
            WebkitMaskImage: `url("${PRODUCT.fastBadgeIcon}")`,
          }}
          aria-hidden="true"
        />
      ) : (
        <svg viewBox="0 0 24 24" width={14} height={14} fill="none" stroke="currentColor" stroke-width={2.4} stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <path d="m5 5 7 7-7 7M12 5l7 7-7 7" />
        </svg>
      )}
      {PRODUCT.fastBadgeLabel}
      {!bare && <span class="fast-badge-speed">{PRODUCT.fastBadgeTokS}+ tok/s</span>}
    </span>
  );
}

export const speedLine = (model: ModelCatalogItem): string =>
  !model.decodeTokS ? '' : isServed(model) ? `${Math.round(model.decodeTokS)} tok/s` : t(model.speedMeasured ? 'grade.measured' : 'grade.estimated', { n: Math.round(model.decodeTokS) });

/** Nothing for a model nobody graded, or from an older app. */
export function ModelGrades({ model, live = false }: { model: ModelCatalogItem; live?: boolean }) {
  const { intelligenceGrade: smart = 0, speedGrade: fast = 0 } = model;
  const speed = speedLine(model);
  if (!smart && !fast) return null;
  return (
    <span class="grades">
      {smart > 0 && <Grade name={t('grade.intelligence')} level={smart} />}
      {fast > 0 && <Grade name={t('grade.speed')} level={fast} detail={speed} />}
      {(speed || model.isFastBadge) && (
        <span class="grade-speed">
          {model.isFastBadge && <FastBadge live={live} />}
          {speed}
        </span>
      )}
    </span>
  );
}
