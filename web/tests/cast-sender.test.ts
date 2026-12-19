// @vitest-environment jsdom
// The Cast sender page runs on students' devices, where a broken fallback or a leaked trust
// token shows nothing on screen. Runs the real page script against a scripted server and peer.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import page from '../../scripts/cast-sender.html?raw';

const script = page.split('<script>')[1]!.split('</script>')[0]!;
const body = page.split('<body>')[1]!.split('<script>')[0]!;

type Call = { url: string; headers: Record<string, string> };
let peer: FakePeer;

class FakePeer extends EventTarget {
  iceGatheringState = 'complete';
  iceConnectionState = 'new';
  connectionState = 'new';
  localDescription = { sdp: 'v=0 offer' };
  oniceconnectionstatechange: (() => void) | null = null;
  constructor() {
    super();
    peer = this;
  }
  createDataChannel = () => ({ readyState: 'connecting', send() {} });
  addTransceiver = () => ({ setCodecPreferences() {} });
  createOffer = async () => ({ sdp: 'v=0 offer' });
  setLocalDescription = async () => {};
  setRemoteDescription = async () => this.ice('connected');
  close() {}
  ice(state: string) {
    this.iceConnectionState = state;
    this.dispatchEvent(new Event('iceconnectionstatechange'));
    this.oniceconnectionstatechange?.();
  }
}

/** Loads the page at `query`, shares the screen and returns every request it made. */
async function share(query: string, offerStatus = 200): Promise<Call[]> {
  const calls: Call[] = [];
  window.history.replaceState(null, '', `/cast${query}`);
  document.body.innerHTML = body;
  const track = { stop() {}, onended: null };
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: { getDisplayMedia: async () => ({ getTracks: () => [track], getVideoTracks: () => [track] }) },
  });
  const context = { drawImage() {}, getImageData: () => ({ data: new Uint8ClampedArray(32 * 18 * 4) }) };
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockReturnValue(context as never);
  vi.spyOn(HTMLCanvasElement.prototype, 'toBlob').mockImplementation((done) => done(new Blob(['jpeg'])));
  vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue();
  vi.spyOn(HTMLMediaElement.prototype, 'readyState', 'get').mockReturnValue(4);
  vi.spyOn(HTMLVideoElement.prototype, 'videoWidth', 'get').mockReturnValue(640);
  vi.spyOn(HTMLVideoElement.prototype, 'videoHeight', 'get').mockReturnValue(360);
  vi.stubGlobal('RTCPeerConnection', FakePeer);
  vi.stubGlobal('fetch', async (url: string, init?: { headers?: Record<string, string> }) => {
    calls.push({ url, headers: init?.headers ?? {} });
    const offer = url.includes('offer') || url.includes('signal');
    const status = offer ? offerStatus : 200;
    const reply = offer ? { sdp: 'v=0 answer' } : { sessionToken: 's', displayName: 'Desk' };
    return { ok: status < 400, status, json: async () => reply, text: async () => JSON.stringify(reply) };
  });
  new Function(script)();
  document.getElementById('btn-share')!.click();
  await vi.waitFor(() => expect(document.getElementById('live-view')!.classList.contains('hidden')).toBe(false));
  return calls;
}

const sent = (calls: Call[], path: string) => calls.filter((c) => c.url.includes(path));

describe('cast sender', () => {
  // Node's own `localStorage` global hides jsdom's, so the page gets this one.
  beforeEach(() => {
    const store = new Map<string, string>();
    Object.defineProperty(window, 'localStorage', {
      configurable: true,
      value: { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => store.set(k, v), removeItem: (k: string) => store.delete(k) },
    });
  });

  afterEach(() => {
    window.dispatchEvent(new Event('pagehide'));
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it('casts over WebRTC and takes over with JPEG frames when the link drops', async () => {
    const calls = await share('?pin=123456');
    expect(sent(calls, '/api/cast/webrtc/offer')[0]?.headers['X-Cast-Pin']).toBe('123456');
    expect(sent(calls, '/api/cast/frame')).toHaveLength(0);
    peer.ice('failed');
    await vi.waitFor(() => expect(sent(calls, '/api/cast/frame').length).toBeGreaterThan(0));
  });

  it('sends JPEG frames when the offer is refused', async () => {
    const calls = await share('?pin=123456', 400);
    await vi.waitFor(() => expect(sent(calls, '/api/cast/frame').length).toBeGreaterThan(0));
  });

  it('keeps a stored trust token away from a server that did not issue it', async () => {
    localStorage.setItem('didactum_cast_trust', 'secret');
    localStorage.setItem('didactum.cast.trustToken', 'secret');
    localStorage.setItem('didactum_cast_trust@http://desk.local', 'secret');
    for (const signal of ['http://evil.example/signal', 'http://evil.example/api/cast/webrtc/offer']) {
      const calls = await share(`?pin=123456&signal=${encodeURIComponent(signal)}`);
      expect(calls.length).toBeGreaterThan(0);
      expect(JSON.stringify(calls)).not.toContain('secret');
      window.dispatchEvent(new Event('pagehide'));
    }
  });
});
