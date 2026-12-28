// Every model this Mac can choose from, by family. Picking one puts it to work.

import { t } from '../i18n';
import { fitText, gigabytes, groupModelsByFamily, servedModel } from '../lib/format';
import type { ModelCatalogItem, OmlxStatus } from '../types';
import { Icon } from './Icons';

/** An older app still lists models its engine cannot run. */
export const runnable = (models: ModelCatalogItem[]): ModelCatalogItem[] =>
  models.filter((m) => !(m as ModelCatalogItem & { unsupported?: boolean }).unsupported);

const leaf = (id: string): string => id.trim().split('/').pop()!.toLowerCase();

/** The catalog entry the engine means by `id`, which it may report owner-prefixed. */
export const findLocalModel = <T extends { id: string }>(models: T[], id: string | null | undefined): T | undefined =>
  id ? (models.find((m) => m.id === id) ?? models.find((m) => leaf(m.id) === leaf(id))) : undefined;

/** What the engine serves but the catalog does not list. */
function unlisted(models: ModelCatalogItem[], status: OmlxStatus | null): ModelCatalogItem[] {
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
  status: OmlxStatus | null;
  /** The model answering now, unless another engine is. */
  activeId: string | null;
  disabled: boolean;
  onPick: (model: ModelCatalogItem) => void;
}) {
  const { status, activeId } = props;
  const models = [...unlisted(props.models, status), ...props.models];
  const active = findLocalModel(models, activeId);
  const facts = (model: ModelCatalogItem) =>
    [
      model.installed ? t('model.downloaded') : t('model.notDownloaded', { size: gigabytes(model.sizeGb) }),
      fitText(model, status?.hardware.totalRamGb),
    ].filter(Boolean);

  return (
    <div class="model-picker">
      {groupModelsByFamily(models).map((group) => (
        <div key={group.family} class="model-family" role="group" aria-label={group.label}>
          <h4>{group.label}</h4>
          {group.models.map((model) => (
            <button
              key={model.id}
              type="button"
              class="model-row"
              data-model={model.id}
              aria-pressed={model === active}
              disabled={props.disabled || (!model.installed && model.shortOfRam)}
              onClick={() => model !== active && props.onPick(model)}
            >
              <strong>{model.displayName || model.shortName}</strong>
              <small>{facts(model).join(' · ')}</small>
              {model === active && <Icon name="check" size={14} />}
            </button>
          ))}
        </div>
      ))}
    </div>
  );
}
