// Which tutor answers: this Mac's own at one of four speeds, or an installed cloud tutor. The
// Studio menu, Settings and the first-run card offer the same choice the same way.

import { type MessageKey, t } from '../i18n';
import { type Engines, installedProviders, type Provider } from '../lib/engines';
import { gigabytes, tierLabel, tierPick, TIERS } from '../lib/format';
import { speedText, timeText, useTransfer } from '../lib/transfer';
import type { InstallProgress, ModelCatalogItem, ModelTier } from '../types';
import { Progress } from './ui';

type SwitchTarget = Exclude<Provider, 'custom'>;

const PROVIDER_LABEL: Record<SwitchTarget, MessageKey> = {
  local_engine: 'engine.localShort',
  agy: 'engine.agy',
  claude: 'engine.claude',
};

/** An app older than this page lists models without tiers. */
export const hasTiers = (models: ModelCatalogItem[]): boolean => models.some((m) => m.tierPicks?.length);

export function TierPicker(props: {
  models: ModelCatalogItem[];
  selected: ModelTier | null;
  disabled: boolean;
  onPick: (tier: ModelTier, model: ModelCatalogItem) => void;
}) {
  const note = (tier: ModelTier, model: ModelCatalogItem | undefined): string => {
    if (model) return model.installed ? '' : `~${gigabytes(model.sizeGb)}`;
    const least = Math.min(...props.models.filter((m) => m.tier === tier && m.minRamGb > 0).map((m) => m.minRamGb));
    return Number.isFinite(least) ? t('model.needs', { size: gigabytes(least) }) : '';
  };
  return (
    <div class="segmented tier-picker" role="group" aria-label={t('tier.label')}>
      {TIERS.map((tier) => {
        const model = tierPick(props.models, tier);
        const detail = note(tier, model);
        return (
          <button
            key={tier}
            type="button"
            data-tier={tier}
            aria-pressed={props.selected === tier}
            disabled={props.disabled || !model}
            title={model?.displayName}
            onClick={() => model && props.selected !== tier && props.onPick(tier, model)}
          >
            <span class="ellipsis">{tierLabel(tier)}</span>
            {detail && <small>{detail}</small>}
          </button>
        );
      })}
    </div>
  );
}

/** `Downloading Balanced Tutor · 42%` over one bar, then how much, how fast and how long. */
export function TutorDownload(props: {
  label: string;
  progress?: InstallProgress | null;
  /** It waits, and goes on where it stopped. */
  paused?: boolean;
  onPause?: () => void;
  onResume?: () => void;
  onCancel?: () => void;
  cancelling?: boolean;
}) {
  const { progress, paused } = props;
  const percent = progress && !progress.error ? progress.percent : null;
  const transfer = useTransfer(paused ? null : progress);
  const { bytesDone: done, bytesTotal: total } = progress ?? {};
  const facts = [
    done != null && total ? t('download.of', { done: gigabytes(done / 1e9), total: gigabytes(total / 1e9) }) : '',
    paused ? t('download.paused') : transfer && speedText(transfer.bytesPerSecond),
    transfer && t('download.left', { time: timeText(transfer.secondsLeft) }),
  ].filter(Boolean);
  return (
    <div class="install-progress" data-testid="model-progress">
      <div class="install-progress-head">
        <span>
          {props.label}
          {percent !== null && ` · ${Math.round(percent)}%`}
        </span>
        {paused && props.onResume ? (
          <button type="button" class="button small" data-action="resume-download" onClick={props.onResume}>
            {t('download.resume')}
          </button>
        ) : (
          // Only bytes can wait: setting up or checking a model cannot.
          props.onPause && Boolean(total) && (
            <button type="button" class="button small ghost" data-action="pause-download" disabled={props.cancelling} onClick={props.onPause}>
              {t('download.pause')}
            </button>
          )
        )}
        {props.onCancel && (
          <button
            type="button"
            class="button small ghost"
            data-action="cancel-download"
            disabled={props.cancelling}
            onClick={props.onCancel}
          >
            {props.cancelling ? t('localEngine.cancelling') : t('common.cancel')}
          </button>
        )}
      </div>
      <Progress value={percent} label={props.label} />
      {facts.length > 0 && <small class="install-progress-facts">{facts.join(' · ')}</small>}
    </div>
  );
}

/** This Mac, or a cloud tutor whose CLI is installed. Absent when there is nothing to switch to. */
export function ProviderSwitch(props: { engines: Engines | null; offline: boolean; busy: boolean; onPick: (provider: SwitchTarget) => void }) {
  const cloud = installedProviders(props.engines);
  if (!props.engines || cloud.length === 0) return null;
  const { provider } = props.engines;
  const current = props.offline && provider !== 'custom' ? 'local_engine' : provider;
  return (
    <div class="segmented studio-providers" role="group" aria-label={t('engine.title')}>
      {(['local_engine', ...cloud] as SwitchTarget[]).map((p) => (
        <button
          key={p}
          type="button"
          aria-pressed={current === p}
          disabled={props.busy || (p !== 'local_engine' && props.offline)}
          title={p !== 'local_engine' && props.offline ? t('engine.offlineBlocked') : undefined}
          onClick={() => props.onPick(p)}
        >
          {t(PROVIDER_LABEL[p])}
        </button>
      ))}
    </div>
  );
}
