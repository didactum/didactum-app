// "Other Local / LAN Server": an Ollama, LM Studio, llama.cpp, MLX-LM or any OpenAI-compatible
// endpoint. Servers found on this Mac are one tap away; anything else takes an address.

import { useState } from 'preact/hooks';
import { t } from '../i18n';
import type { CustomEngine, Selection } from '../lib/engines';

const MANUAL = '';

export function CustomServerPicker(props: {
  custom: CustomEngine;
  busy: boolean;
  onUse: (next: Selection) => void;
}) {
  const { custom } = props;
  const saved = custom.url && !custom.discovered.some((d) => d.baseUrl === custom.url) ? custom.url : null;
  const [source, setSource] = useState(custom.url && !saved ? custom.url : (saved ? MANUAL : (custom.discovered[0]?.baseUrl ?? MANUAL)));
  const [url, setUrl] = useState(saved ?? '');
  const [key, setKey] = useState('');
  const [model, setModel] = useState(custom.model ?? '');

  const found = custom.discovered.find((d) => d.baseUrl === source);
  const address = found ? found.baseUrl : url.trim();
  const known = found?.models ?? (address === custom.url ? custom.models : []);
  const chosen = model.trim() || known[0] || '';

  return (
    <div class="studio-field" data-testid="custom-server">
      <span class="studio-field-label" id="studio-custom-label">
        {t('engine.customTitle')}
      </span>
      <span class="studio-select">
        <select
          aria-labelledby="studio-custom-label"
          value={source}
          disabled={props.busy}
          onChange={(e) => {
            setSource(e.currentTarget.value);
            setModel('');
          }}
        >
          {custom.discovered.map((d) => (
            <option key={d.baseUrl} value={d.baseUrl}>
              {d.label}
            </option>
          ))}
          <option value={MANUAL}>{t('engine.customAddress')}</option>
        </select>
      </span>
      {!found && (
        <input
          type="url"
          class="studio-input"
          aria-label={t('engine.customAddress')}
          placeholder="http://192.0.2.20:1234"
          value={url}
          disabled={props.busy}
          onInput={(e) => setUrl(e.currentTarget.value)}
        />
      )}
      {!found && (
        <input
          type="password"
          class="studio-input"
          aria-label={t('engine.customKey')}
          placeholder={custom.keySet ? '••••••••' : t('engine.customKey')}
          autocomplete="off"
          value={key}
          disabled={props.busy}
          onInput={(e) => setKey(e.currentTarget.value)}
        />
      )}
      <input
        class="studio-input"
        list="studio-custom-models"
        aria-label={t('engine.model')}
        placeholder={t('engine.model')}
        value={model || known[0] || ''}
        disabled={props.busy}
        onInput={(e) => setModel(e.currentTarget.value)}
      />
      <datalist id="studio-custom-models">
        {known.map((m) => (
          <option key={m} value={m} />
        ))}
      </datalist>
      <button
        type="button"
        class="button small primary"
        data-action="use-custom-server"
        disabled={props.busy || !address || !chosen}
        onClick={() =>
          props.onUse({
            provider: 'custom',
            customUrl: address,
            customModel: chosen,
            ...(key.trim() ? { customApiKey: key.trim() } : {}),
          })
        }
      >
        {t('engine.customUse')}
      </button>
    </div>
  );
}
