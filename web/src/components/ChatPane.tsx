import { useEffect, useLayoutEffect, useRef, useState } from 'preact/hooks';
import type { Chat } from '../hooks/useChat';
import { ACCEPT } from '../lib/files';
import { Markdown } from '../lib/markdown';
import { type LiveTurn, type ToolActivity, turnActive } from '../lib/stream';
import { plural } from '../lib/format';
import type { AttachmentRecord, ChatMessage } from '../types';
import { Icon } from './Icons';

const STARTERS: { text: string; attach?: boolean }[] = [
  { text: 'Upload lecture slides or notes to generate an interactive lesson + quiz', attach: true },
  { text: 'Explain Fourier Transforms with an interactive wave visualizer' },
  { text: 'Quiz me on my weakest topics' },
];

const RUNNING_LABEL: Record<string, string> = {
  create_explainer: 'Building an interactive lesson…',
  patch_explainer: 'Revising the lesson…',
  create_quiz: 'Writing a quiz…',
  create_flashcards: 'Making flashcards…',
  organize_library: 'Filing it in your library…',
  link_concepts: 'Linking concepts…',
  search_library: 'Searching your library…',
  get_explainer: 'Reading an explainer…',
  log_mastery: 'Noting your progress…',
};

function Thinking({ text, live }: { text: string; live: boolean }) {
  return (
    <details class={`thinking ${live ? 'live' : ''}`}>
      <summary>
        <Icon name="chevron" size={13} class="twist" />
        {live ? 'Thinking…' : 'Reasoning'}
      </summary>
      <div>{text}</div>
    </details>
  );
}

function ToolPill({ tool, onOpen }: { tool: ToolActivity; onOpen: (id: string) => void }) {
  const label = tool.running ? (RUNNING_LABEL[tool.name] ?? `Running ${tool.name}…`) : tool.summary || tool.name;
  const className = `tool-pill ${tool.running ? 'running' : tool.ok ? 'ok' : 'failed'}`;
  const icon = <Icon name={tool.running ? 'tool' : tool.ok ? 'check' : 'alert'} size={13} />;
  if (tool.explainerId && tool.ok && !tool.running) {
    return (
      <button type="button" class={className} onClick={() => onOpen(tool.explainerId!)} title="Open in the canvas">
        {icon}
        <span>{label}</span>
        <Icon name="chevron" size={13} />
      </button>
    );
  }
  return (
    <div class={className}>
      {icon}
      <span>{label}</span>
    </div>
  );
}

function Chip({ record, filename, onRemove }: { record: AttachmentRecord | null; filename: string; onRemove?: () => void }) {
  return (
    <span class={`chip ${record ? '' : 'uploading'}`}>
      <Icon name="file" size={13} />
      <span class="ellipsis">{filename}</span>
      {record?.pageCount ? <span class="chip-meta">{plural(record.pageCount, 'page')}</span> : null}
      {!record && <span class="chip-meta">reading…</span>}
      {onRemove && (
        <button type="button" aria-label={`Remove ${filename}`} onClick={onRemove}>
          <Icon name="close" size={12} />
        </button>
      )}
    </span>
  );
}

function Message({ message, onOpen, tutorName }: { message: ChatMessage; onOpen: (id: string) => void; tutorName: string }) {
  if (message.role === 'user') {
    return (
      <article class="msg msg-user" aria-label="You">
        {message.attachments.length > 0 && (
          <div class="chips">
            {message.attachments.map((a) => (
              <Chip key={a.id} record={a} filename={a.filename} />
            ))}
          </div>
        )}
        <p>{message.content}</p>
      </article>
    );
  }
  if (message.role !== 'assistant') return null;
  return (
    <article class="msg msg-tutor" aria-label={tutorName}>
      {message.reasoning && <Thinking text={message.reasoning} live={false} />}
      {message.toolCalls.map((t) => (
        <ToolPill key={t.id} tool={{ ...t, running: false }} onOpen={onOpen} />
      ))}
      <Markdown text={message.content} />
    </article>
  );
}

function Live({ turn, onOpen, tutorName }: { turn: LiveTurn; onOpen: (id: string) => void; tutorName: string }) {
  const active = turnActive(turn);
  return (
    <article class="msg msg-tutor" aria-label={tutorName} aria-busy={active}>
      {turn.thinking && <Thinking text={turn.thinking} live={active && !turn.text} />}
      {turn.tools.map((t) => (
        <ToolPill key={t.id} tool={t} onOpen={onOpen} />
      ))}
      {turn.text && <Markdown text={turn.text} />}
      {active && !turn.text && !turn.thinking && !turn.tools.some((t) => t.running) && (
        <p class="waiting">
          <span />
          <span />
          <span />
        </p>
      )}
      {turn.status === 'stopped' && <p class="turn-note">Stopped.</p>}
    </article>
  );
}

export function ChatPane(props: {
  chat: Chat;
  aiReady: boolean;
  /** What to call the tutor in copy: the loaded model's family, or `Tutor`. */
  tutorName: string;
  activeExplainer: { id: string; title: string } | null;
  onOpenExplainer: (id: string) => void;
  /** Absent while Kiosk Mode is locked: the engine is not the learner's to configure. */
  onSetupAi?: () => void;
  /** Deep Reasoning: the model thinks before answering. Quick (off) answers sooner. */
  thinking: boolean;
  onThinking: (on: boolean) => void;
}) {
  const { chat } = props;
  const [dragging, setDragging] = useState(false);
  const scroller = useRef<HTMLDivElement>(null);
  const picker = useRef<HTMLInputElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const pinned = useRef(true);
  const busy = turnActive(chat.turn);
  const uploading = chat.attachments.some((a) => !a.record);
  const canSend = !busy && !uploading && (chat.draft.trim() !== '' || chat.attachments.length > 0);

  // Follow the stream unless the student has scrolled up to read.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && pinned.current) el.scrollTop = el.scrollHeight;
  });
  useEffect(() => {
    pinned.current = true;
  }, [chat.activeId]);
  useEffect(() => {
    if (chat.focusRequest) input.current?.focus();
  }, [chat.focusRequest]);
  useLayoutEffect(() => {
    const el = input.current;
    if (!el) return;
    el.style.height = 'auto';
    el.style.height = `${Math.min(el.scrollHeight + 2, 180)}px`;
  }, [chat.draft]);

  const submit = () => {
    if (!canSend) return;
    pinned.current = true;
    void chat.send(chat.draft, { activeExplainerId: props.activeExplainer?.id, fromComposer: true });
  };

  const empty = chat.messages.length === 0 && !chat.turn;

  return (
    <section
      class={`chat ${dragging ? 'dragging' : ''}`}
      aria-label="Tutor chat"
      onDragOver={(e) => {
        if (!e.dataTransfer?.types.includes('Files')) return;
        e.preventDefault();
        setDragging(true);
      }}
      onDragLeave={(e) => !e.currentTarget.contains(e.relatedTarget as Node | null) && setDragging(false)}
      onDrop={(e) => {
        e.preventDefault();
        setDragging(false);
        if (e.dataTransfer?.files.length) void chat.addFiles(Array.from(e.dataTransfer.files));
      }}
    >
      <div
        class="chat-scroll"
        ref={scroller}
        onScroll={(e) => {
          const el = e.currentTarget;
          pinned.current = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
        }}
      >
        {empty ? (
          <div class="chat-empty">
            <h1>What are we studying?</h1>
            <p>Your tutor runs on this Mac. It teaches, builds interactive lessons and files them in your library.</p>
            <ul>
              {STARTERS.map((starter) => (
                <li key={starter.text}>
                  <button
                    type="button"
                    onClick={() => (starter.attach ? picker.current?.click() : chat.prefill(starter.text))}
                  >
                    <Icon name={starter.attach ? 'attach' : 'spark'} />
                    <span>{starter.text}</span>
                  </button>
                </li>
              ))}
            </ul>
          </div>
        ) : (
          <div class="thread">
            {chat.messages.map((m) => (
              <Message key={m.id} message={m} onOpen={props.onOpenExplainer} tutorName={props.tutorName} />
            ))}
            {chat.turn && <Live turn={chat.turn} onOpen={props.onOpenExplainer} tutorName={props.tutorName} />}
            {chat.turn?.status === 'error' && (
              <div class="notice bad" role="alert">
                <Icon name="alert" />
                <p>{props.tutorName} could not answer. {chat.turn.error}</p>
                <button type="button" class="button" onClick={() => chat.retry(props.activeExplainer?.id)}>
                  Try again
                </button>
              </div>
            )}
          </div>
        )}
      </div>

      <div class="composer-wrap">
        {!props.aiReady &&
          (props.onSetupAi ? (
            <button type="button" class="notice setup" onClick={props.onSetupAi}>
              <Icon name="cpu" />
              <p>Local AI is not running. Your library still works offline.</p>
              <strong>Set up</strong>
            </button>
          ) : (
            <div class="notice" role="status">
              <Icon name="cpu" />
              <p>Local AI is not running. Your library still works offline.</p>
            </div>
          ))}
        <form
          class="composer"
          onSubmit={(e) => {
            e.preventDefault();
            submit();
          }}
        >
          {chat.attachments.length > 0 && (
            <div class="chips">
              {chat.attachments.map((a) => (
                <Chip key={a.key} record={a.record} filename={a.filename} onRemove={() => chat.removeAttachment(a.key)} />
              ))}
            </div>
          )}
          {props.activeExplainer && (
            <p class="composer-context">
              <Icon name="link" size={12} />
              <span class="ellipsis">Asking about “{props.activeExplainer.title}”</span>
            </p>
          )}
          <textarea
            ref={input}
            rows={1}
            value={chat.draft}
            aria-label={`Message ${props.tutorName}`}
            placeholder="Ask, or drop in slides and notes…"
            onInput={(e) => chat.setDraft(e.currentTarget.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
                e.preventDefault();
                submit();
              }
            }}
            onPaste={(e) => {
              const files = Array.from(e.clipboardData?.files ?? []);
              if (!files.length) return;
              e.preventDefault();
              void chat.addFiles(files);
            }}
          />
          <div class="composer-bar">
            <input
              ref={picker}
              type="file"
              multiple
              hidden
              accept={ACCEPT}
              onChange={(e) => {
                void chat.addFiles(Array.from(e.currentTarget.files ?? []));
                e.currentTarget.value = '';
              }}
            />
            <span class="composer-tools">
              <button type="button" class="button ghost" onClick={() => picker.current?.click()}>
                <Icon name="attach" />
                Attach
              </button>
              <span class="segmented reasoning-toggle" role="group" aria-label="Reasoning">
                <button
                  type="button"
                  aria-pressed={!props.thinking}
                  title="Answers start right away"
                  onClick={() => props.onThinking(false)}
                >
                  Quick
                </button>
                <button
                  type="button"
                  aria-pressed={props.thinking}
                  title="Thinks it through first: slower, for hard problems"
                  onClick={() => props.onThinking(true)}
                >
                  Deep Reasoning
                </button>
              </span>
            </span>
            {busy ? (
              <button type="button" class="button stop" disabled={chat.turn?.status === 'stopping'} onClick={() => void chat.stop()}>
                <Icon name="stop" size={14} />
                {chat.turn?.status === 'stopping' ? 'Stopping…' : 'Stop'}
              </button>
            ) : (
              <button type="submit" class="button primary" disabled={!canSend}>
                <Icon name="send" size={14} />
                Send
              </button>
            )}
          </div>
        </form>
      </div>
      {dragging && (
        <div class="drop-veil" aria-hidden="true">
          <Icon name="attach" size={28} />
          <p>Drop PDFs, images, notes or code</p>
        </div>
      )}
    </section>
  );
}
