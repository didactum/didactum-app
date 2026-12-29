// Which tutor answers: this Mac's own at one of four speeds, or an installed cloud tutor. The
// Studio menu, Settings and the first-run card offer the same choice the same way.

import { useState } from 'preact/hooks';
import { type MessageKey, t } from '../i18n';
import { type Engines, installedProviders, type Provider } from '../lib/engines';
import { gigabytes, tierLabel, tierPick, TIERS } from '../lib/format';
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

/** `Downloading Balanced Tutor · 42%` over one bar. */
export function TutorDownload(props: {
  label: string;
  progress?: InstallProgress | null;
  onCancel?: () => void;
  cancelling?: boolean;
}) {
  const percent = props.progress && !props.progress.error ? props.progress.percent : null;
  return (
    <div class="install-progress" data-testid="model-progress">
      <div class="install-progress-head">
        <span>
          {props.label}
          {percent !== null && ` · ${Math.round(percent)}%`}
        </span>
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

export interface FirstRun {
  models: ModelCatalogItem[];
  model: ModelCatalogItem;
  /** Null when an older app lists no tiers. */
  tier: ModelTier | null;
  onTier: (tier: ModelTier) => void;
  busy: boolean;
  progress: InstallProgress | null;
  run: () => void;
  onCancel?: () => void;
  cancelling?: boolean;
}

/** No tutor on this Mac yet: one tap downloads one. The question already asked goes out by itself. */
export function FirstRunCard(props: FirstRun) {
  const { model, tier, busy, progress } = props;
  const [choosing, setChoosing] = useState(false);
  const name = tier ? tierLabel(tier) : model.displayName;
  const downloading = tier ? t('tier.downloading', { tier: name }) : t('localEngine.downloadingModel', { name });
  const facts = model.installed ? name : `${name} (~${gigabytes(model.sizeGb)})`;
  return (
    <section class="notice first-run" aria-label={t('chat.firstTitle')}>
      <strong>{t('chat.firstTitle')}</strong>
      {busy ? (
        <TutorDownload
          label={progress?.done ? t('chat.tutorStarting') : downloading}
          progress={progress?.done ? null : progress}
          onCancel={progress?.done ? undefined : props.onCancel}
          cancelling={props.cancelling}
        />
      ) : (
        <>
          <p>{t('chat.firstBody', { tutor: facts })}</p>
          {choosing && (
            <TierPicker models={props.models} selected={tier} disabled={false} onPick={(next) => props.onTier(next)} />
          )}
          <div class="first-run-actions">
            <button type="button" class="button primary" onClick={props.run}>
              {t('chat.firstStart')}
            </button>
            {tier && !choosing && (
              <button type="button" class="link" onClick={() => setChoosing(true)}>
                {t('chat.firstSpeed')}
              </button>
            )}
          </div>
        </>
      )}
    </section>
  );
}
