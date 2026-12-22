import { useEffect, useState } from 'preact/hooks';
import { t } from '../i18n';
import type { Arrival } from '../lib/handover';
import { IconButton } from './ui';

export function PaneLine(props: {
  arrivals: Arrival[];
  openId: string | null;
  said: string;
  inline?: boolean;
  onOpen: (a: Arrival) => void;
  onDismiss: (a: Arrival) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const [first, ...rest] = props.arrivals;

  useEffect(() => {
    if (rest.length === 0) setExpanded(false);
  }, [rest.length]);

  const labelFor = (a: Arrival) => {
    const title = a.title || a.slug || a.id;
    return t(a.id === props.openId ? 'live.newVersion' : 'live.ready', { title });
  };

  const wrapClass = props.inline
    ? first
      ? 'pane-line-wrap inline'
      : 'pane-line-wrap inline empty'
    : 'pane-line-wrap';

  return (
    <div class={wrapClass}>
      <span class="pane-line-sr" role="status" aria-live="polite">
        {props.said}
      </span>
      {first && (
        <div class="pane-line">
          <span class="pane-line-text" dir="auto">
            {labelFor(first)}
          </span>
          <button type="button" class="button small" onClick={() => props.onOpen(first)}>
            {t(first.id === props.openId ? 'live.show' : 'live.open')}
          </button>
          {rest.length > 0 && (
            <button
              type="button"
              class="button small ghost pane-line-more"
              aria-expanded={expanded}
              onClick={() => setExpanded((open) => !open)}
            >
              {t('live.more', { n: rest.length })}
            </button>
          )}
          <IconButton icon="close" label={t('common.dismiss')} onClick={() => props.onDismiss(first)} />
        </div>
      )}
      {first && expanded && rest.length > 0 && (
        <div class="pane-line-list" role="list">
          {rest.map((item) => (
            <div class="pane-line-list-row" role="listitem" key={item.id}>
              <button
                type="button"
                class="pane-line-list-open"
                onClick={() => {
                  setExpanded(false);
                  props.onOpen(item);
                }}
              >
                <span class="pane-line-text" dir="auto">
                  {labelFor(item)}
                </span>
              </button>
              <IconButton icon="close" label={t('common.dismiss')} onClick={() => props.onDismiss(item)} />
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
