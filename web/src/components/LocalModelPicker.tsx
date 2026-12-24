// The one offline-model picker, shared by the Studio menu and Settings & Updates, so both
// places name, size, group and warn about a model the same way.

import type { ComponentChildren } from 'preact';
import { t } from '../i18n';
import { gigabytes, groupModelsByFamily, servedModel } from '../lib/format';
import type { InstallProgress, ModelCatalogItem, OmlxStatus } from '../types';
import { Icon } from './Icons';
import { Progress } from './ui';

/** The engine a model needs before this Mac can run it, when it cannot yet. */
export const needsEngine = (model: ModelCatalogItem): string | undefined =>
  (model as ModelCatalogItem & { needsEngine?: string }).needsEngine;

const leaf = (id: string): string => id.trim().split('/').pop()!.toLowerCase();

/** The catalog entry the engine means by `id`, which it may report owner-prefixed. */
export const findLocalModel = <T extends { id: string }>(models: T[], id: string | null | undefined): T | undefined =>
  id ? (models.find((m) => m.id === id) ?? models.find((m) => leaf(m.id) === leaf(id))) : undefined;

export function LocalModelPicker(props: {
  models: ModelCatalogItem[];
  status: OmlxStatus | null;
  selectedId: string;
  disabled: boolean;
  onPick: (id: string) => void;
  downloading?: ModelCatalogItem | null;
  progress?: InstallProgress | null;
  /** Shows the "Model" heading above the list, where no section title already says it. */
  labelled?: boolean;
  /** Sits beside the list. */
  children?: ComponentChildren;
}) {
  const { models, status, selectedId, downloading } = props;
  const active = servedModel(status);
  const current = findLocalModel(models, active);
  const ready = (m: ModelCatalogItem) => m.installed && !needsEngine(m);
  const installed = models.filter(ready).sort((a, b) => Number(b === current) - Number(a === current));
  const downloadable = models.filter((m) => !ready(m));
  // What the engine serves but the catalog does not list, or everything it holds before the catalog is read.
  const unlisted = (models.length ? [active] : [active, ...(status?.loadedModels ?? [])]).filter(
    (id, at, all): id is string => Boolean(id?.trim()) && all.indexOf(id) === at && !findLocalModel(models, id),
  );
  if (models.length === 0 && unlisted.length === 0) return null;

  const label = (model: ModelCatalogItem) => {
    const parts = [model.displayName || model.shortName];
    const engine = needsEngine(model);
    if (engine) return [...parts, t('omlx.needsEngine', { engine })].join(' · ');
    if (!model.installed && model.sizeGb > 0) parts.push(gigabytes(model.sizeGb));
    if (model.recommendedForHost) {
      if (installed.length === 0) parts.push(t('omlx.recommended'));
    } else if (model.shortOfRam) {
      parts.push(t('omlx.needsRam', { gb: model.minRamGb }));
    }
    return parts.join(' · ');
  };
  const option = (model: ModelCatalogItem) => (
    <option key={model.id} value={model.id} disabled={Boolean(needsEngine(model))}>
      {label(model)}
    </option>
  );
  const percent = props.progress && !props.progress.error ? props.progress.percent : null;
  const message = props.progress && !props.progress.error ? props.progress.message : '';

  return (
    <div class="model-picker">
      {props.labelled && (
        <span class="studio-field-label" aria-hidden="true">
          {t('engine.model')}
        </span>
      )}
      <div class="model-picker-row">
        <span class="studio-select model-picker-select">
          <select
            aria-label={t('engine.model')}
            value={selectedId}
            disabled={props.disabled}
            onChange={(e) => props.onPick(e.currentTarget.value)}
          >
            {selectedId === '' && (
              <option value="" disabled>
                {t('engine.model')}
              </option>
            )}
            {(installed.length > 0 || unlisted.length > 0) && (
              <optgroup label={t('omlx.modelReady')}>
                {unlisted.map((id) => (
                  <option key={id} value={id}>
                    {(id === active && status?.servedModelName) || id}
                  </option>
                ))}
                {installed.map(option)}
              </optgroup>
            )}
            {groupModelsByFamily(downloadable).map((group) => (
              <optgroup key={group.family} label={group.label}>
                {group.models.map(option)}
              </optgroup>
            ))}
          </select>
          <Icon name="down" size={13} />
        </span>
        {props.children}
      </div>
      {downloading && (
        <div class="install-progress" data-testid="model-progress">
          <Progress value={percent} label={t('omlx.downloadingModel', { name: downloading.displayName })} />
          <p class="studio-note">
            {message || t('omlx.downloadingModel', { name: downloading.displayName })}
            {percent !== null ? ` · ${Math.round(percent)}%` : ''}
          </p>
        </div>
      )}
    </div>
  );
}
