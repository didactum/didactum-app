// Kiosk-safe Engine, Model & Effort picker: stays completely hidden when `agy` is not installed
// on the Mac, and remains accessible even while Kiosk Mode is locked when `agy` is present.

import { useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { errorText, refreshAgyModels, setInferenceSelection } from '../api';
import { type MessageKey, t } from '../i18n';
import { modelShortName, servedModel } from '../lib/format';
import type { AgyEffort, AgyModel, AgyStatus, EngineProvider, OmlxStatus } from '../types';
import { Icon } from './Icons';
import { notify } from './ui';

const EFFORTS: readonly AgyEffort[] = ['low', 'medium', 'high', 'xhigh', 'max'];

const effortLabel = (effort: AgyEffort): string => t(`engine.effort.${effort}` as MessageKey);

/** Strips redundant trailing `(Medium)` / `(High)` from a model label for the compact pill. */
function compactModelLabel(model: AgyModel | undefined, fallbackId: string | null): string {
  const raw = model?.label || fallbackId || '';
  return raw.replace(/\s*\((low|medium|high|xhigh|max)\)\s*$/i, '').trim() || raw;
}

function modelFamily(model: AgyModel): string {
  const lower = model.id.toLowerCase();
  if (lower.startsWith('claude')) return 'Claude';
  if (lower.startsWith('gemini')) return 'Gemini';
  return t('engine.familyOther');
}

export interface EnginePickerProps {
  agy: AgyStatus | null;
  omlx: OmlxStatus | null;
  offlineMode: boolean;
  onChange: (next: AgyStatus) => void;
}

export function EnginePicker(props: EnginePickerProps) {
  const { agy, omlx, offlineMode, onChange } = props;
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [query, setQuery] = useState('');
  const anchor = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onPointerDown = (event: PointerEvent) => {
      if (anchor.current && !anchor.current.contains(event.target as Node)) setOpen(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        setOpen(false);
      }
    };
    document.addEventListener('pointerdown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('pointerdown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  const installed = agy?.installed === true;
  const provider: EngineProvider = agy?.engineProvider === 'agy' ? 'agy' : 'omlx';
  const activeEffort: AgyEffort = agy?.agyEffort ?? 'medium';
  const activeModelId = agy?.agyModel ?? agy?.defaultModel ?? agy?.models[0]?.id ?? null;
  const activeModel = agy?.models.find((m) => m.id === activeModelId);

  const groupedModels = useMemo(() => {
    const models = agy?.models ?? [];
    const needle = query.trim().toLowerCase();
    const filtered = needle
      ? models.filter((m) => m.label.toLowerCase().includes(needle) || m.id.toLowerCase().includes(needle))
      : models;
    const byFamily = new Map<string, AgyModel[]>();
    for (const model of filtered) {
      const fam = modelFamily(model);
      byFamily.set(fam, [...(byFamily.get(fam) ?? []), model]);
    }
    return [...byFamily.entries()];
  }, [agy?.models, query]);

  if (!installed || !agy) return null;

  const localModelName = modelShortName(servedModel(omlx)) || 'oMLX';
  const pillText =
    provider === 'agy'
      ? `${t('engine.agy')} · ${compactModelLabel(activeModel, activeModelId)} · ${effortLabel(activeEffort)}`
      : `${t('engine.localShort')} · ${localModelName}`;

  const applySelection = async (next: {
    provider: EngineProvider;
    agyModel?: string;
    agyEffort?: AgyEffort;
  }) => {
    if (busy) return;
    setBusy(true);
    try {
      const updated = await setInferenceSelection(next);
      onChange(updated);
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      setBusy(false);
    }
  };

  const handleRefresh = async () => {
    if (refreshing) return;
    setRefreshing(true);
    try {
      const updated = await refreshAgyModels();
      onChange(updated);
    } catch (error) {
      notify(errorText(error), 'bad');
    } finally {
      setRefreshing(false);
    }
  };

  return (
    <div class="engine-anchor" ref={anchor}>
      <button
        type="button"
        class={`engine-pill ${provider === 'agy' ? 'agy' : 'local'}`}
        aria-haspopup="true"
        aria-expanded={open}
        aria-label={t('engine.pickerLabel')}
        title={pillText}
        onClick={() => setOpen((v) => !v)}
      >
        <Icon name={provider === 'agy' ? 'spark' : 'cpu'} size={13} />
        <span class="ellipsis">{pillText}</span>
        <Icon name="down" size={12} />
      </button>

      {open && (
        <div class="popover engine-popover" role="dialog" aria-label={t('engine.title')}>
          <div class="engine-head">
            <strong>{t('engine.title')}</strong>
            <span class="engine-badge" title={t('engine.kioskSafe')}>
              <Icon name="lock" size={11} />
              <span>{t('engine.kioskSafe')}</span>
            </span>
          </div>

          <div class="segmented engine-provider-toggle" role="group" aria-label={t('engine.title')}>
            <button
              type="button"
              aria-pressed={provider === 'omlx'}
              disabled={busy}
              onClick={() => void applySelection({ provider: 'omlx' })}
            >
              {t('engine.local')}
            </button>
            <button
              type="button"
              aria-pressed={provider === 'agy'}
              disabled={busy || offlineMode}
              title={offlineMode ? t('engine.offlineBlocked') : undefined}
              onClick={() =>
                void applySelection({
                  provider: 'agy',
                  agyModel: activeModelId ?? undefined,
                  agyEffort: activeEffort,
                })
              }
            >
              {t('engine.agy')}
            </button>
          </div>

          {offlineMode && <p class="engine-note">{t('engine.offlineBlocked')}</p>}

          {provider === 'agy' && !offlineMode && (
            <>
              <div class="engine-section">
                <div class="engine-section-head">
                  <span>{t('engine.model')}</span>
                  <button
                    type="button"
                    class="button ghost small"
                    aria-label={t('engine.refresh')}
                    disabled={refreshing}
                    onClick={() => void handleRefresh()}
                  >
                    <Icon name="reload" size={12} />
                  </button>
                </div>

                {agy.models.length > 6 && (
                  <input
                    type="search"
                    class="engine-search"
                    placeholder={t('engine.modelSearch')}
                    aria-label={t('engine.modelSearch')}
                    value={query}
                    onInput={(e) => setQuery(e.currentTarget.value)}
                  />
                )}

                {agy.models.length === 0 ? (
                  <p class="engine-note">{agy.error || t('engine.noModels')}</p>
                ) : (
                  <div class="engine-model-list" role="listbox" aria-label={t('engine.model')}>
                    {groupedModels.map(([family, models]) => (
                      <div key={family} class="engine-model-group">
                        <div class="engine-group-label">{family}</div>
                        {models.map((m) => (
                          <button
                            key={m.id}
                            type="button"
                            role="option"
                            class="engine-model-option"
                            aria-selected={m.id === activeModelId}
                            disabled={busy}
                            onClick={() =>
                              void applySelection({
                                provider: 'agy',
                                agyModel: m.id,
                                agyEffort: activeEffort,
                              })
                            }
                          >
                            <span class="ellipsis">{m.label}</span>
                            {m.id === activeModelId && <Icon name="check" size={13} />}
                          </button>
                        ))}
                      </div>
                    ))}
                  </div>
                )}
              </div>

              <div class="engine-section">
                <div class="engine-section-head">
                  <span>{t('engine.effort')}</span>
                </div>
                <div class="segmented engine-effort-toggle" role="group" aria-label={t('engine.effort')}>
                  {EFFORTS.map((effort) => (
                    <button
                      key={effort}
                      type="button"
                      aria-pressed={activeEffort === effort}
                      disabled={busy}
                      onClick={() =>
                        void applySelection({
                          provider: 'agy',
                          agyModel: activeModelId ?? undefined,
                          agyEffort: effort,
                        })
                      }
                    >
                      {effortLabel(effort)}
                    </button>
                  ))}
                </div>
              </div>
            </>
          )}
        </div>
      )}
    </div>
  );
}
