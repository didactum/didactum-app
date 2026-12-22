import { t, useLocale } from '../i18n';
import type { ExplainerVersion } from '../types';

export function formatTimelineWhen(createdAt: number, locale: string): string {
  return new Intl.DateTimeFormat(locale, {
    month: 'short',
    day: 'numeric',
    hour: 'numeric',
    minute: '2-digit',
  }).format(new Date(createdAt * 1000));
}

export function Timeline(props: {
  versions: ExplainerVersion[];
  shown: number;
  current: number;
  busy: boolean;
  onPick: (version: number) => void;
  onBringBack: () => void;
}) {
  const locale = useLocale();
  const ordered = [...props.versions].sort((a, b) => a.version - b.version);
  const found = ordered.findIndex((v) => v.version === props.shown);
  const at = found >= 0 ? found : Math.max(0, ordered.length - 1);
  const entry = ordered[at];
  const latest = props.shown === props.current;
  const when = formatTimelineWhen(entry?.createdAt ?? 0, locale);
  const label = latest ? t('timeline.now') : t('timeline.asItWas', { when });
  const note = entry?.note || undefined;

  const pick = (raw: string) => {
    const next = ordered[Number(raw)];
    if (next && next.version !== props.shown) props.onPick(next.version);
  };

  return (
    <span class="timeline" role="group" aria-label={t('timeline.label')}>
      <input
        type="range"
        min={0}
        max={Math.max(0, ordered.length - 1)}
        step={1}
        value={at}
        aria-label={t('timeline.label')}
        aria-valuetext={label}
        title={note}
        onInput={(e) => pick(e.currentTarget.value)}
        onChange={(e) => pick(e.currentTarget.value)}
        style={{ inlineSize: `${Math.min(160, 24 + ordered.length * 16)}px` }}
      />
      <span class="timeline-when" aria-live="polite">
        {label}
      </span>
      {!latest && (
        <button type="button" class="button small" disabled={props.busy} onClick={props.onBringBack}>
          {t('timeline.bringBack')}
        </button>
      )}
    </span>
  );
}
