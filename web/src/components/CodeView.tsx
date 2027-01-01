// Code mode: the coding agents on this Mac, one switch each, and what they have asked of the
// local model.

import { useCallback, useEffect, useState } from 'preact/hooks';
import { call, errorText } from '../api';
import { BRAND } from '../brand.generated';
import { getLocale, t } from '../i18n';
import type { AgentList, AgentTraffic, CodingAgent } from '../types';
import { Icon } from './Icons';
import { notify } from './ui';

const POLL_MS = 2000;
/** While an answer is being written. */
const LIVE_POLL_MS = 500;

const fail = (reason: unknown) => notify(errorText(reason), 'bad');
const canConnect = (agent: CodingAgent) => !agent.enrolled && agent.problem === null;
/** On the local model, by our switch or by an entry of the person's own. */
const isConnected = (agent: CodingAgent) => agent.enrolled || Boolean(agent.via);

const stateLine = (agent: CodingAgent, model: string | null): string => {
  if (!agent.enrolled) return agent.via ? t('code.via', { name: agent.via }) : t('code.found');
  if (agent.effect === 'default') return t('code.usingModel', { model: model ?? '' });
  return agent.effect === 'model' ? t('code.addedModel') : t('code.addedTool', { brand: BRAND.DISPLAY });
};

function Diff({ text }: { text: string }) {
  return (
    <pre class="agent-diff" dir="ltr">
      {text
        .replace(/\n$/, '')
        .split('\n')
        .map((line, i) => (
          <span key={i} class={line.startsWith('+') ? 'add' : line.startsWith('-') ? 'del' : undefined}>
            {line}
            {'\n'}
          </span>
        ))}
    </pre>
  );
}

function Agent(props: { agent: CodingAgent; model: string | null; busy: boolean; onToggle: () => void }) {
  const { agent } = props;
  const [open, setOpen] = useState(false);
  return (
    <li class="agent">
      <div class="agent-row">
        <div class="agent-name">
          <strong>{agent.name}</strong>
          <small>{agent.problem ?? stateLine(agent, props.model)}</small>
          {agent.enrolled && agent.nextStep && <small>{agent.nextStep}</small>}
        </div>
        {agent.diff && (agent.enrolled || props.model) && (
          <button type="button" class="button small ghost" aria-expanded={open} onClick={() => setOpen(!open)}>
            {t('code.changes')}
          </button>
        )}
        <button
          type="button"
          role="switch"
          class="switch"
          aria-checked={agent.enrolled}
          aria-label={t('code.toggle', { name: agent.name })}
          disabled={props.busy || (!agent.enrolled && (!props.model || !canConnect(agent)))}
          onClick={props.onToggle}
        />
      </div>
      {open && agent.diff && (
        <div class="agent-changes">
          <p dir="ltr">{agent.configPath}</p>
          <Diff text={agent.diff} />
          <p>{t('code.kept')}</p>
        </div>
      )}
    </li>
  );
}

function Traffic({ traffic, gatewayUrl }: { traffic: AgentTraffic | null; gatewayUrl: string }) {
  const number = new Intl.NumberFormat(getLocale());
  const time = new Intl.DateTimeFormat(getLocale(), { timeStyle: 'medium' });
  const speed = traffic?.requests.find((r) => r.tokS !== null)?.tokS;
  const writing = traffic?.requests.some((r) => r.live) === true;
  const address = `${gatewayUrl}/v1`;
  return (
    <aside class="traffic" aria-label={t('code.traffic')}>
      <h2>{t('code.traffic')}</h2>
      <p class="traffic-address">
        <span dir="auto">{t('code.address', { address })}</span>
        <button
          type="button"
          class="icon-button"
          aria-label={t('code.copyAddress')}
          title={t('code.copyAddress')}
          onClick={() =>
            void navigator.clipboard.writeText(address).then(
              () => notify(t('chat.copied')),
              () => notify(t('common.copyFailed'), 'bad'),
            )
          }
        >
          <Icon name="copy" size={14} />
        </button>
      </p>
      <dl class="tally">
        <div>
          <dt>{t('code.written')}</dt>
          <dd data-testid="words-written">{number.format(traffic?.localWordsWritten ?? 0)}</dd>
        </div>
        <div>
          <dt>{t('code.sent')}</dt>
          <dd data-testid="words-sent">{number.format(traffic?.externalWordsSent ?? 0)}</dd>
        </div>
        {speed != null && (
          <div>
            <dt>{t('code.speed')}</dt>
            <dd data-testid="speed" class={writing ? 'racing' : undefined}>{number.format(Math.round(speed))}</dd>
          </div>
        )}
      </dl>
      {!traffic?.requests.length ? (
        <p class="traffic-idle">{t('code.idle')}</p>
      ) : (
        <ol class="flow">
          {traffic.requests.map((r) => (
            <li key={r.id} class={r.ok ? undefined : 'failed'}>
              <strong>{r.agent}</strong>
              <time>{time.format(r.at)}</time>
              <code dir="ltr">{r.path}</code>
              <span>
                {t('code.request', { words: number.format(r.words), seconds: number.format(Math.max(1, Math.round(r.ms / 100)) / 10) })}
              </span>
            </li>
          ))}
        </ol>
      )}
    </aside>
  );
}

export function CodeView({ onGetModel }: { onGetModel: () => void }) {
  const [list, setList] = useState<AgentList | null>(null);
  const [traffic, setTraffic] = useState<AgentTraffic | null>(null);
  const [busy, setBusy] = useState<ReadonlySet<string>>(new Set());

  const load = useCallback(() => call<AgentList>('agents_list').then(setList, fail), []);
  useEffect(() => {
    void load();
    let timer: ReturnType<typeof setTimeout>;
    let gone = false;
    const poll = async () => {
      const next = document.visibilityState === 'hidden' ? null : await call<AgentTraffic>('agents_traffic').catch(() => null);
      if (gone) return;
      if (next) setTraffic(next);
      timer = setTimeout(() => void poll(), next?.requests.some((r) => r.live) ? LIVE_POLL_MS : POLL_MS);
    };
    void poll();
    // A file edited, or an agent installed, while the app was in the background.
    window.addEventListener('focus', load);
    return () => {
      gone = true;
      clearTimeout(timer);
      window.removeEventListener('focus', load);
    };
  }, [load]);

  /** Turn each on or off in turn; the first refusal ends it, since the rest would be refused too. */
  const toggle = async (agents: CodingAgent[]) => {
    const ids = agents.map((a) => a.id);
    setBusy((now) => new Set([...now, ...ids]));
    try {
      let kept = false;
      for (const { id, enrolled } of agents) {
        if (enrolled) kept = (await call<{ restored: string }>('agents_disenroll', { id })).restored === 'edited' || kept;
        else await call('agents_enroll', { id });
      }
      if (agents[0]?.enrolled) notify(t(kept ? 'code.editsKept' : 'code.restored'));
    } catch (reason) {
      fail(reason);
    }
    await load();
    setBusy((now) => new Set([...now].filter((id) => !ids.includes(id))));
  };

  if (!list) return <section class="code" aria-busy="true" />;
  const found = list.agents.filter((a) => a.detected);
  const missing = list.agents.filter((a) => !a.detected);
  const connected = found.filter((a) => a.enrolled);
  const open = found.filter((a) => canConnect(a) && !a.via);

  return (
    <section class="code" aria-label={t('code.title')}>
      <div class="code-agents">
        <header>
          <h1>{t('code.title')}</h1>
          {found.length > 0 && <p>{t('code.connected', { n: found.filter(isConnected).length, total: found.length })}</p>}
        </header>
        {list.problem && <p class="code-problem">{list.problem}</p>}
        {!list.model && (
          <p class="code-problem">
            {t('code.needModel')}{' '}
            <button type="button" class="button small" onClick={onGetModel}>
              {t('code.getModel')}
            </button>
          </p>
        )}
        {connected.length > 0 && <p class="code-note">{t('code.keepOpen', { brand: BRAND.DISPLAY })}</p>}
        {found.length > 1 && (
          <div class="code-all">
            {open.length > 0 && (
              <button type="button" class="button small" disabled={!list.model || busy.size > 0} onClick={() => void toggle(open)}>
                {t('code.connectAll')}
              </button>
            )}
            {connected.length > 0 && (
              <button type="button" class="button small ghost" disabled={busy.size > 0} onClick={() => void toggle(connected)}>
                {t('code.restoreAll')}
              </button>
            )}
          </div>
        )}
        {found.length === 0 ? (
          <p class="code-note">{t('code.none')}</p>
        ) : (
          <ul class="agents">
            {found.map((agent) => (
              <Agent
                key={agent.id}
                agent={agent}
                model={list.model}
                busy={busy.has(agent.id)}
                onToggle={() => void toggle([agent])}
              />
            ))}
          </ul>
        )}
        {missing.length > 0 && (
          <p class="code-missing">{t('code.notInstalled', { names: missing.map((a) => a.name).join(', ') })}</p>
        )}
      </div>
      <Traffic traffic={traffic} gatewayUrl={list.gatewayUrl} />
    </section>
  );
}
