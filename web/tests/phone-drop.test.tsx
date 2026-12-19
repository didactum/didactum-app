// @vitest-environment jsdom
// Verifies the minimal Attach popover ("Choose files…" | "From phone") and Exam Kiosk fallback.
import { render } from 'preact';
import { act } from 'preact/test-utils';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { EventHandlers } from '../src/api';
import type { AttachmentRecord, Conversation, KioskStatus, LearnerProfile, OmlxStatus, ProfilesState, Settings, StudyStats } from '../src/types';

const { startPhoneDrop, stopPhoneDrop, call, getCastStatus, subscribers } = vi.hoisted(() => ({
  startPhoneDrop: vi.fn(),
  stopPhoneDrop: vi.fn().mockResolvedValue({ ok: true }),
  call: vi.fn(),
  getCastStatus: vi.fn(),
  subscribers: [] as EventHandlers[],
}));

vi.mock('../src/api', async (orig) => {
  const actual = await orig<typeof import('../src/api')>();
  return {
    ...actual,
    call,
    getCastStatus,
    getEnginesStatus: vi.fn(() => Promise.reject(new Error('not unified'))),
    getAgyStatus: vi.fn(() => Promise.reject(new Error('no agy'))),
    getClaudeStatus: vi.fn(() => Promise.reject(new Error('no claude'))),
    subscribeEvents: (handlers: EventHandlers) => {
      subscribers.push(handlers);
      return () => {
        const idx = subscribers.indexOf(handlers);
        if (idx >= 0) subscribers.splice(idx, 1);
      };
    },
    startPhoneDrop,
    stopPhoneDrop,
  };
});

vi.mock('../src/hooks/useAppUpdate', () => ({
  consumeHotReloadState: async () => null,
  useHotUpdateReload: () => {},
  useAppUpdate: () => ({ update: null, applying: false, restart: () => {} }),
}));

vi.mock('../src/lib/telemetry', () => ({
  installErrorReporting: () => () => {},
  reportExplainer: () => {},
}));

import { App } from '../src/app';
import { ChatPane } from '../src/components/ChatPane';
import { hasCreationIntent } from '../src/components/StageCraftingOverlay';
import { ATTACHMENT_ONLY_PROMPT } from '../src/hooks/useChat';

const baseChat = () => ({
  activeId: 'conv-1',
  messages: [],
  attachments: [],
  draft: '',
  setDraft: vi.fn(),
  addFiles: vi.fn(),
  removeAttachment: vi.fn(),
  send: vi.fn(),
  retry: vi.fn(),
  stop: vi.fn(),
});

afterEach(() => {
  startPhoneDrop.mockReset();
  stopPhoneDrop.mockClear();
  call.mockReset();
  getCastStatus.mockReset();
  subscribers.length = 0;
  document.body.innerHTML = '';
});

describe('Attach popover (file picker & phone drop)', () => {
  it('opens a compact Choose files / From phone menu, shows the QR code, and stops on Escape', async () => {
    startPhoneDrop.mockResolvedValue({
      url: 'http://127.0.0.1:54321/d/abc123',
      qrSvg: '<svg data-testid="phone-qr"></svg>',
      token: 'abc123',
    });

    const root = document.createElement('div');
    document.body.appendChild(root);
    act(() =>
      render(
        <ChatPane
          chat={baseChat() as never}
          aiReady
          tutorName="Tutor"
          activeExplainer={null}
          onOpenExplainer={() => {}}
          thinking={false}
          onThinking={() => {}}
          phoneAttachAllowed
        />,
        root,
      ),
    );

    const attachBtn = Array.from(root.querySelectorAll('button')).find((b) => b.textContent?.includes('Attach'))!;
    expect(attachBtn).toBeTruthy();

    // Open menu
    act(() => attachBtn.click());
    const items = Array.from(root.querySelectorAll('[role="menuitem"]'));
    expect(items.map((el) => el.textContent?.trim())).toEqual(['Choose files…', 'From phone']);

    // Click "From phone" -> renders compact QR popover
    await act(async () => {
      (items[1] as HTMLButtonElement).click();
      await Promise.resolve();
    });
    expect(startPhoneDrop).toHaveBeenCalledWith('conv-1');
    expect(root.querySelector('[data-testid="phone-qr"]')).not.toBeNull();
    expect(root.querySelector('.attach-qr-url')?.textContent).toBe('http://127.0.0.1:54321/d/abc123');

    // Escape closes popover and stops the ephemeral LAN listener
    act(() => {
      document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    });
    expect(root.querySelector('.attach-popover')).toBeNull();
    expect(stopPhoneDrop).toHaveBeenCalledTimes(1);
  });

  it('skips the phone menu in Exam Kiosk Mode and invokes the file picker directly', () => {
    const root = document.createElement('div');
    document.body.appendChild(root);
    act(() =>
      render(
        <ChatPane
          chat={baseChat() as never}
          aiReady
          tutorName="Tutor"
          activeExplainer={null}
          onOpenExplainer={() => {}}
          thinking={false}
          onThinking={() => {}}
          phoneAttachAllowed={false}
        />,
        root,
      ),
    );

    const fileInput = root.querySelector<HTMLInputElement>('input[type="file"]')!;
    const clickSpy = vi.spyOn(fileInput, 'click');
    const attachBtn = Array.from(root.querySelectorAll('button')).find((b) => b.textContent?.includes('Attach'))!;

    act(() => attachBtn.click());
    expect(clickSpy).toHaveBeenCalledTimes(1);
    expect(root.querySelector('.attach-popover')).toBeNull();
  });
});

describe('zero-click PhoneDrop auto-send in App', () => {
  const settle = () =>
    act(async () => {
      for (let i = 0; i < 8; i++) await Promise.resolve();
    });

  const phoneAttachment: AttachmentRecord = {
    id: 'att-phone-1',
    conversationId: 'conv-1',
    messageId: null,
    filename: 'worksheet.jpg',
    mimeType: 'image/jpeg',
    byteSize: 4096,
    pageCount: null,
    createdAt: 1,
  };

  const setupAppMocks = (opts: { running?: boolean } = {}) => {
    const settings: Settings = {
      theme: 'dark',
      offlineMode: true,
      activeModel: 'inkling-26b',
      onboardingCompleted: true,
    };
    const omlx: OmlxStatus = {
      installed: true,
      installSource: 'external',
      binaryPath: null,
      omlxVersion: '0.9.0',
      running: opts.running ?? true,
      loading: false,
      offlineMode: true,
      baseUrl: 'http://127.0.0.1:8000',
      activeModel: opts.running === false ? null : 'inkling-26b',
      loadedModels: opts.running === false ? [] : ['inkling-26b'],
      hardware: {
        arch: 'arm64',
        isAppleSilicon: true,
        macosVersion: '15.0',
        totalRamGb: 64,
        recommendedRamBudgetGb: 32,
        freeDiskGb: 200,
        tier: 'high',
      },
      lastError: null,
    };
    const profile: LearnerProfile = {
      configured: true,
      who: 'Student',
      location: 'Earth',
      useCase: 'Study',
      level: 'Intermediate',
      answerLength: 'Concise',
      sources: 'Textbooks',
      hates: 'Fluff',
      risk: 'Low',
      language: 'en',
    };
    const profiles: ProfilesState = {
      activeProfileId: 'p1',
      profiles: [{ id: 'p1', name: 'Learner 1', color: '#4f46e5', createdAt: 1, lastUsedAt: 1 }],
    };
    const kiosk: KioskStatus = {
      active: false,
      hasPassword: true,
      autoEnter: false,
      lockedUntilMs: null,
      failedAttempts: 0,
      supported: true,
    };
    const stats: StudyStats = {
      totalExplainers: 0,
      totalSubjects: 0,
      totalFlashcards: 0,
      dueFlashcards: 0,
      averageMastery: 0,
      totalQuizzesTaken: 0,
    };
    const conv: Conversation = {
      id: 'conv-1',
      title: 'New Chat',
      subjectId: null,
      activeExplainerId: null,
      messageCount: 0,
      createdAt: 1,
      updatedAt: 1,
    };
    getCastStatus.mockResolvedValue({
      running: false,
      port: null,
      lanIp: null,
      url: null,
      httpsUrl: null,
      loopbackBaseUrl: null,
      streamToken: null,
      pin: null,
      sessionToken: null,
      qrSvg: null,
      connectedDevice: null,
      lastFrameAt: null,
      frameSeq: 0,
      width: null,
      height: null,
      sightEnabled: false,
      captureIntervalSecs: 10,
      snapshotCount: 0,
      airplayReady: false,
      dialReady: false,
    });
    call.mockImplementation(async (cmd: string, args: Record<string, unknown> = {}) => {
      switch (cmd) {
        case 'profiles_list':
          return profiles;
        case 'get_settings':
          return settings;
        case 'omlx_status':
          return omlx;
        case 'kiosk_status':
          return kiosk;
        case 'get_learner_profile':
          return profile;
        case 'app_update_resume':
          return { conversationId: null };
        case 'list_subjects_tree':
          return [];
        case 'get_study_stats':
          return stats;
        case 'list_explainers':
          return [];
        case 'list_conversations':
          return [conv];
        case 'list_messages':
          return [];
        case 'create_conversation':
          return conv;
        case 'open_attachment_showing':
          return { attachment: phoneAttachment, kind: 'image', pages: [''], pageImageBase: null };
        case 'send_chat_message':
          return {
            userMessage: {
              id: 'msg-1',
              conversationId: String(args.conversationId),
              role: 'user',
              content: String(args.content ?? ''),
              reasoning: null,
              toolCalls: [],
              attachments: [phoneAttachment],
              createdAt: 1,
            },
          };
        default:
          return {};
      }
    });
  };

  it('closes the QR popover and auto-sends with workbench creation intent when idle, ready, and draft is empty', async () => {
    setupAppMocks({ running: true });
    startPhoneDrop.mockResolvedValue({
      url: 'http://127.0.0.1:54321/d/abc123',
      qrSvg: '<svg data-testid="phone-qr"></svg>',
      token: 'abc123',
    });

    const root = document.createElement('div');
    document.body.appendChild(root);
    await act(() => void render(<App />, root));
    await settle();

    // Open Attach -> From phone QR popover
    const attachBtn = Array.from(root.querySelectorAll('button')).find((b) => b.textContent?.includes('Attach'))!;
    act(() => attachBtn.click());
    const fromPhone = Array.from(root.querySelectorAll('[role="menuitem"]'))[1] as HTMLButtonElement;
    await act(async () => {
      fromPhone.click();
      await Promise.resolve();
    });
    await settle();
    expect(root.querySelector('[data-testid="phone-qr"]')).not.toBeNull();

    // Emit phoneDropAttached for active/matching conversation
    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.phoneDropAttached?.({ conversationId: null, attachment: phoneAttachment });
      }
    });
    await settle();

    expect(root.querySelector('.attach-popover')).toBeNull();
    expect(stopPhoneDrop).toHaveBeenCalledTimes(1);

    const sendCall = call.mock.calls.find(([cmd]) => cmd === 'send_chat_message');
    expect(sendCall).toBeDefined();
    expect(sendCall![1]).toMatchObject({
      attachmentIds: ['att-phone-1'],
    });
    expect(hasCreationIntent(String(sendCall![1].content))).toBe(true);
    expect(ATTACHMENT_ONLY_PROMPT.length).toBeGreaterThan(20);
  });

  it('keeps the attachment chip in the composer without auto-sending when draft is non-empty or AI is not ready', async () => {
    setupAppMocks({ running: false });
    const root = document.createElement('div');
    document.body.appendChild(root);
    await act(() => void render(<App />, root));
    await settle();

    await act(async () => {
      for (const sub of [...subscribers]) {
        sub.phoneDropAttached?.({ conversationId: null, attachment: phoneAttachment });
      }
    });
    await settle();

    expect(call.mock.calls.some(([cmd]) => cmd === 'send_chat_message')).toBe(false);
    expect(root.querySelector('.chips')?.textContent).toContain('worksheet.jpg');
  });
});
