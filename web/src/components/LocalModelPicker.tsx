// Every model this Mac can choose from, by family. Picking one puts it to work.

import { Fragment } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { t } from '../i18n';
import { fitText, gigabytes, groupModelsByFamily, modelMarks, servedModel } from '../lib/format';
import type { ModelCatalogItem, LocalEngineStatus } from '../types';
import { Icon } from './Icons';
import { ModelGrades } from './ModelGrades';

/** An older app still lists models its engine cannot run. */
export const runnable = (models: ModelCatalogItem[]): ModelCatalogItem[] =>
  models.filter((m) => !(m as ModelCatalogItem & { unsupported?: boolean }).unsupported);

const leaf = (id: string): string => id.trim().split('/').pop()!.toLowerCase();

/** The catalog entry the engine means by `id`, which it may report owner-prefixed. */
export const findLocalModel = <T extends { id: string }>(models: T[], id: string | null | undefined): T | undefined =>
  id ? (models.find((m) => m.id === id) ?? models.find((m) => leaf(m.id) === leaf(id))) : undefined;

/** The folder's own `owner/name`, since two owners can share a model name. */
export const folderId = (model: ModelCatalogItem): string =>
  model.localId ??
  (model.repoId.includes('/') && model.localPath?.endsWith(`/${model.repoId}`) ? model.repoId : model.id);

/** What the engine serves but the catalog does not list. */
function unlisted(models: ModelCatalogItem[], status: LocalEngineStatus | null): ModelCatalogItem[] {
  const id = servedModel(status);
  if (!id || findLocalModel(models, id)) return [];
  const name = status?.servedModelName || leaf(id);
  return [
    {
      id, repoId: id, displayName: name, shortName: name, family: '', familyLabel: name, sizeGb: 0, minRamGb: 0, supportsVision: false,
      recommendedForHost: false, shortOfRam: false, fitLabel: '', installed: true, localPath: null,
    },
  ];
}

export function LocalModelPicker(props: {
  models: ModelCatalogItem[];
  status: LocalEngineStatus | null;
  /** The model answering now, unless another engine is. */
  activeId: string | null;
  disabled: boolean;
  onPick: (model: ModelCatalogItem) => void;
  onDelete?: (model: ModelCatalogItem) => void;
  /** A row asks to confirm its removal. */
  onConfirmDelete?: () => void;
  /** Changing it takes back an open confirm. */
  confirmReset?: number;
  deletingId?: string | null;
  /** What a model costs on this plan, where that differs between models. */
  priceOf?: (model: ModelCatalogItem) => string;
  /** Say how fast the marked models are, for people who read such figures. */
  figures?: boolean;
}) {
  const { status, activeId } = props;
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const deletable = Boolean(props.onDelete);
  // A confirm answers for the list it was asked about.
  useEffect(() => setConfirmDeleteId(null), [props.models, props.disabled, deletable, activeId, props.confirmReset]);
  const models = [...unlisted(props.models, status), ...props.models];
  const active = findLocalModel(models, activeId);
  const facts = (model: ModelCatalogItem) =>
    [
      model.installed ? t('model.downloaded') : t('model.notDownloaded', { size: gigabytes(model.sizeGb) }),
      fitText(model, status?.hardware.totalRamGb),
      props.priceOf?.(model),
    ].filter(Boolean);

  return (
    <div class="model-picker">
      {groupModelsByFamily(models).map((group) => (
        <div key={group.family} class="model-family" role="group" aria-label={group.label}>
          <h4>{group.label}</h4>
          {group.models.map((model) => {
            const canDelete = Boolean(props.onDelete && model.installed && model.localPath);
            const confirming = canDelete && confirmDeleteId === model.id;
            const label = model.displayName || model.shortName;
            const rowButton = (
              <button
                key={canDelete ? undefined : model.id}
                type="button"
                class="model-row"
                data-model={model.id}
                aria-pressed={model === active}
                disabled={props.disabled || (!model.installed && model.shortOfRam)}
                onClick={() => {
                  setConfirmDeleteId(null);
                  if (model !== active) props.onPick(model);
                }}
              >
                <strong>{label}</strong>
                <small>
                  {modelMarks(model, props.figures === true).map((mark) => (
                    <Fragment key={mark}>
                      <b>{mark}</b>
                      {' · '}
                    </Fragment>
                  ))}
                  {facts(model).join(' · ')}
                </small>
                <ModelGrades model={model} live={model === active} />
                {model === active && <Icon name="check" size={14} />}
              </button>
            );
            if (!canDelete) return rowButton;
            return (
              <div key={model.id} class="model-item">
                {rowButton}
                {confirming ? (
                  <span class="model-delete-confirm">
                    <button
                      type="button"
                      class="button small danger"
                      data-action="confirm-delete-model"
                      data-delete-model={model.id}
                      disabled={props.disabled || props.deletingId === model.id}
                      onClick={() => {
                        setConfirmDeleteId(null);
                        props.onDelete?.(model);
                      }}
                    >
                      {t('model.removeConfirm')}
                    </button>
                    <button
                      type="button"
                      class="button small ghost"
                      data-action="cancel-delete-model"
                      disabled={props.disabled}
                      onClick={() => setConfirmDeleteId(null)}
                    >
                      {t('common.cancel')}
                    </button>
                  </span>
                ) : (
                  <button
                    type="button"
                    class="model-delete-btn"
                    data-action="delete-model"
                    data-delete-model={model.id}
                    aria-label={t('model.removeLabel', { name: label })}
                    title={t('model.removeLabel', { name: label })}
                    disabled={props.disabled || props.deletingId === model.id}
                    onClick={() => {
                      props.onConfirmDelete?.();
                      setConfirmDeleteId(model.id);
                    }}
                  >
                    <Icon name="trash" size={14} />
                  </button>
                )}
              </div>
            );
          })}
        </div>
      ))}
    </div>
  );
}
