import { useEffect, useRef, useState } from 'preact/hooks';
import type { TrailItem } from '../hooks/useTrail';
import { t } from '../i18n';
import { hasIcon, Icon } from './Icons';

export function TrailBar(props: {
  items: TrailItem[];
  currentId: string | null;
  rtl: boolean;
  onOpen: (explainerId: string) => void;
}) {
  const buttonsRef = useRef<(HTMLButtonElement | null)[]>([]);
  const currentIdx = props.items.findIndex((item) => item.explainerId === props.currentId);
  const [focusIdx, setFocusIdx] = useState(currentIdx >= 0 ? currentIdx : 0);

  useEffect(() => {
    setFocusIdx(currentIdx >= 0 ? currentIdx : 0);
  }, [currentIdx, props.items.length]);

  useEffect(() => {
    if (currentIdx >= 0) {
      buttonsRef.current[currentIdx]?.scrollIntoView?.({ inline: 'nearest', block: 'nearest' });
    }
  }, [props.currentId, currentIdx]);

  if (!props.items.some((item) => item.explainerId !== props.currentId)) return null;

  const safeFocusIdx = focusIdx >= 0 && focusIdx < props.items.length ? focusIdx : 0;

  const onKeyDown = (event: KeyboardEvent, idx: number) => {
    const last = props.items.length - 1;
    let next: number | null = null;
    if (event.key === 'ArrowRight') next = Math.min(last, Math.max(0, idx + (props.rtl ? -1 : 1)));
    else if (event.key === 'ArrowLeft') next = Math.min(last, Math.max(0, idx + (props.rtl ? 1 : -1)));
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = last;
    if (next === null) return;
    event.preventDefault();
    setFocusIdx(next);
    buttonsRef.current[next]?.focus();
  };

  return (
    <nav class="trail-bar" aria-label={t('trail.label')}>
      <ul role="list">
        {props.items.map((item, idx) => {
          const current = item.explainerId === props.currentId;
          const iconName = hasIcon(item.kind) ? item.kind : 'explainer';
          return (
            <li key={item.explainerId}>
              <button
                ref={(el) => {
                  buttonsRef.current[idx] = el;
                }}
                type="button"
                class="trail-item"
                aria-current={current ? 'true' : undefined}
                tabIndex={idx === safeFocusIdx ? 0 : -1}
                title={item.title}
                onClick={() => props.onOpen(item.explainerId)}
                onFocus={() => setFocusIdx(idx)}
                onKeyDown={(e) => onKeyDown(e, idx)}
              >
                <Icon name={iconName} size={14} />
                <span class="ellipsis" dir="auto">{item.title}</span>
                {item.fresh && <span class="trail-new">{t('trail.new')}</span>}
              </button>
            </li>
          );
        })}
      </ul>
    </nav>
  );
}
