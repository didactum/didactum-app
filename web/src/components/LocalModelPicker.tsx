// Every model this Mac can choose from, by family. Picking one puts it to work.

import { Fragment } from 'preact';
import { useEffect, useState } from 'preact/hooks';
import { BRAND, PRODUCT } from '../brand.generated';
import { t } from '../i18n';
import { fitText, gigabytes, groupModelsByFamily, groupModelsForHost, isServed, managedExternally, modelMarks, servedModel } from '../lib/format';
import type { InstallProgress, ModelCatalogItem, LocalEngineStatus } from '../types';
import { Icon } from './Icons';
import { ModelGrades } from './ModelGrades';
import { TutorDownload } from './TierPicker';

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
  /** Group host-first, fastest qualifying models on top. */
  hostFirst?: boolean;
  /** Active/paused download rendered inline directly below the clicked model row. */
  download?: {
    targetId: string;
    label: string;
    progress: InstallProgress | null;
    paused: boolean;
    onPause: () => void;
    onResume: () => void;
    onCancel?: () => void;
    cancelling: boolean;
  } | null;
  /** A model that did not arrive or start, said beneath its row until it is tried again. */
  failure?: { targetId: string; message: string; onRetry: () => void } | null;
}) {
  const { status, activeId } = props;
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
  const deletable = Boolean(props.onDelete);
  // A confirm answers for the list it was asked about.
  useEffect(() => setConfirmDeleteId(null), [props.models, props.disabled, deletable, activeId, props.confirmReset]);
  const models = [...unlisted(props.models, status), ...props.models];
  const active = findLocalModel(models, activeId);
  const external = managedExternally(status);
  const facts = (model: ModelCatalogItem) =>
    [
      isServed(model) && (props.hostFirst || external)
        ? [!props.hostFirst && t('model.connectedServer'), !model.decodeTokS && '—'].filter(Boolean).join(' · ')
        : model.installed
          ? t('model.downloaded')
          : t('model.notDownloaded', { size: gigabytes(model.sizeGb) }),
      fitText(model, status?.hardware.totalRamGb),
      props.priceOf?.(model),
    ].filter(Boolean);

  const fastLabel = PRODUCT.fastBadgeLabel || BRAND.DISPLAY;
  const tiny = props.hostFirst ? [] : models.filter((m) => m.tinyForHost);
  const groups = props.hostFirst
    ? groupModelsForHost(models, active?.id ?? null, fastLabel, status?.baseUrl)
    : [
        ...groupModelsByFamily(models.filter((m) => !m.tinyForHost)),
        ...(tiny.length ? [{ family: 'tiny', label: t('model.tinyGroup'), models: tiny, folded: true }] : []),
      ];

  return (
    <div class="model-picker">
      {groups.map((group) => {
        const rows = group.models.map((model) => {
            const canDelete = Boolean(props.onDelete && model.installed && model.localPath);
            const confirming = canDelete && confirmDeleteId === model.id;
            const label = model.displayName || model.shortName;
            const downloadingHere = props.download && props.download.targetId === model.id;
            const failed = props.failure?.targetId === model.id ? props.failure : null;
            const inlineDownload = failed ? (
              <p class="work-error model-failed" role="alert">
                <span>{failed.message}</span>
                <button type="button" class="button small" disabled={props.disabled} onClick={failed.onRetry}>
                  {t('common.tryAgain')}
                </button>
              </p>
            ) : downloadingHere ? (
              <div class="model-inline-download">
                <TutorDownload
                  label={props.download!.label}
                  progress={props.download!.progress}
                  paused={props.download!.paused}
                  onPause={props.download!.onPause}
                  onResume={props.download!.onResume}
                  onCancel={props.download!.onCancel}
                  cancelling={props.download!.cancelling}
                />
              </div>
            ) : null;
            const rowButton = (
              <button
                key={canDelete || inlineDownload ? undefined : model.id}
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
            if (!canDelete) {
              if (!inlineDownload) return rowButton;
              return (
                <div key={model.id} class="model-row-wrap">
                  {rowButton}
                  {inlineDownload}
                </div>
              );
            }
            return (
              <div key={model.id} class="model-row-wrap">
                <div class="model-item">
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
                {inlineDownload}
              </div>
            );
          });
        return group.folded ? (
          <details key={group.family} class="model-family" open={group.models.includes(active!)}>
            <summary>{group.label}</summary>
            {rows}
          </details>
        ) : (
          <div key={group.family} class="model-family" role="group" aria-label={group.label}>
            <h4>{group.label}</h4>
            {rows}
          </div>
        );
      })}
    </div>
  );
}
