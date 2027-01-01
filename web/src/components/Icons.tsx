// One icon set, drawn on a 24px grid with a single stroke weight.

import { DISPLAY, MARK_URI, PRODUCT } from '../brand.generated';

const PATHS = {
  search: 'M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14Zm5 12 4 4',
  plus: 'M12 5v14M5 12h14',
  library: 'M5 4h4v16H5zM9 4h4v16H9zM14.5 4.8l3.9-1 3.6 15.4-3.9 1z',
  due: 'M12 8v5l3 2M12 4a9 9 0 1 0 0 18 9 9 0 0 0 0-18ZM9 2h6',
  lesson: 'M3 5h6a3 3 0 0 1 3 3v12a3 3 0 0 0-3-2H3zM21 5h-6a3 3 0 0 0-3 3v12a3 3 0 0 1 3-2h6z',
  quiz: 'M9.2 9a3 3 0 1 1 4.2 2.8c-.9.4-1.4 1.1-1.4 2V15M12 18.6v.1M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20Z',
  flashcards: 'M7 8h13a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H7a1 1 0 0 1-1-1V9a1 1 0 0 1 1-1ZM3 15V5a1 1 0 0 1 1-1h13',
  explainer: 'M3 12c3 0 3-6 6-6s3 12 6 12 3-6 6-6',
  cheatsheet: 'M6 3h9l4 4v14H6zM15 3v4h4M9 12h7M9 16h7M9 8h3',
  board: 'M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z',
  slideshow: 'M3 5h18v14H3zM9 5v14',
  notebook: 'M6 3h9l4 4v14H6zM15 3v4h4',
  test: 'm5 12 5 5 9-10',
  play: 'M8 5v14l11-7z',
  pause: 'M7 5h3v14H7zM14 5h3v14h-3z',
  weak: 'M4 4v16h16M7 9l4 4 3-3 5 6M19 12v4h-4',
  pin: 'M9 3h6l-1 6 3 3v2H7v-2l3-3zM12 14v7',
  graph: 'M6 7a2.5 2.5 0 1 0 0-.1zM18 9a2.5 2.5 0 1 0 0-.1zM11 19a2.5 2.5 0 1 0 0-.1zM8.4 7.3l7.2 1.2M7 9.3l3 7.4M16.5 11l-4 6',
  chat: 'M4 5h16v11H10l-5 4v-4H4z',
  chevron: 'm9 6 6 6-6 6',
  down: 'm6 9 6 6 6-6',
  close: 'M6 6l12 12M18 6 6 18',
  trash: 'M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13M10 11v5M14 11v5',
  sun: 'M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8ZM12 2v2M12 20v2M4.9 4.9l1.4 1.4M17.7 17.7l1.4 1.4M2 12h2M20 12h2M4.9 19.1l1.4-1.4M17.7 6.3l1.4-1.4',
  moon: 'M20 14.5A8.5 8.5 0 0 1 9.5 4a8.5 8.5 0 1 0 10.5 10.5Z',
  sidebar: 'M3 5h18v14H3zM9 5v14',
  focus: 'M8 3H3v5M16 3h5v5M8 21H3v-5M16 21h5v-5',
  unfocus: 'M3 8h5V3M21 8h-5V3M3 16h5v5M21 16h-5v5',
  download: 'M12 3v12M7 11l5 5 5-5M4 20h16',
  print: 'M6 9V3h12v6M6 18H4a2 2 0 0 1-2-2v-5a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2v5a2 2 0 0 1-2 2h-2M6 14h12v7H6z',
  tag: 'M3 12V4h8l10 10-8 8zM7.5 8.5v.1',
  attach: 'M20 11.5 12.2 19.3a5 5 0 0 1-7-7l8.5-8.5a3.3 3.3 0 0 1 4.7 4.7l-8.5 8.5a1.7 1.7 0 0 1-2.4-2.4L15 7.1',
  send: 'M12 20V5M6 11l6-6 6 6',
  stop: 'M7 7h10v10H7z',
  check: 'm5 12 5 5 9-10',
  alert: 'M12 3 2 21h20zM12 10v5M12 18v.1',
  spark: 'M12 3l1.8 5.4L19 10l-5.2 1.6L12 17l-1.8-5.4L5 10l5.2-1.6zM19 16v5M16.5 18.5h5',
  tool: 'M14 6a4 4 0 0 0-5 5l-6 6 3 3 6-6a4 4 0 0 0 5-5l-3 3-3-3z',
  cpu: 'M7 7h10v10H7zM10 10h4v4h-4zM9 3v4M15 3v4M9 17v4M15 17v4M3 9h4M3 15h4M17 9h4M17 15h4',
  file: 'M6 3h9l4 4v14H6zM15 3v4h4',
  folder: 'M3 6h6l2 2h10v11H3z',
  arrow: 'M5 12h14M13 6l6 6-6 6',
  history: 'M4 5v5h5M4.5 10A8 8 0 1 1 4 13M12 8v5l3 2',
  link: 'M10 14a4 4 0 0 0 6 0l3-3a4 4 0 0 0-6-6l-1 1M14 10a4 4 0 0 0-6 0l-3 3a4 4 0 0 0 6 6l1-1',
  reload: 'M20 5v5h-5M19.5 10A8 8 0 1 0 20 13',
  lock: 'M7 11V8a5 5 0 0 1 10 0v3M5 11h14v10H5zM12 15v2.5',
  user: 'M12 4a4 4 0 1 0 0 8 4 4 0 0 0 0-8ZM4 21a8 8 0 0 1 16 0',
  copy: 'M9 9h11v11H9zM5 15V4h11',
  airdrop: 'M12 13.5v.1M8.6 16.9a4.8 4.8 0 1 1 6.8 0M5.8 19.7a8.8 8.8 0 1 1 12.4 0',
  globe: 'M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18ZM3.5 9h17M3.5 15h17M12 3c-2.4 2.6-3.6 5.6-3.6 9s1.2 6.4 3.6 9M12 3c2.4 2.6 3.6 5.6 3.6 9s-1.2 6.4-3.6 9',
  more: 'M5 11a1 1 0 1 0 0 2 1 1 0 0 0 0-2ZM12 11a1 1 0 1 0 0 2 1 1 0 0 0 0-2ZM19 11a1 1 0 1 0 0 2 1 1 0 0 0 0-2Z',
  selector: 'm8 9 4-4 4 4M8 15l4 4 4-4',
  settings: 'M4 7h9M17 7h3M4 17h3M11 17h9M15 5v4M9 15v4',
  mic: 'M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3ZM19 11a7 7 0 0 1-14 0M12 18v3M8 21h8',
  volume: 'M11 5 6 9H2v6h4l5 4V5ZM15.5 8.5a5 5 0 0 1 0 7M18.5 5.5a9 9 0 0 1 0 13',
  cast: 'M2 8V6a2 2 0 0 1 2-2h16a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2h-6M2 12a8 8 0 0 1 8 8M2 16a4 4 0 0 1 4 4M2 20h.01',
  pen: 'M12 20h9M16.5 3.5a2.1 2.1 0 0 1 3 3L7 19l-4 1 1-4Z',
} as const;

export type IconName = keyof typeof PATHS;

export const hasIcon = (name: string): name is IconName =>
  Object.prototype.hasOwnProperty.call(PATHS, name);

export function Icon({ name, size = 16, class: className }: { name: IconName; size?: number; class?: string }) {
  return (
    <svg
      class={className ? `icon ${className}` : 'icon'}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill={name === 'stop' ? 'currentColor' : 'none'}
      stroke="currentColor"
      stroke-width="1.7"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
      data-icon={name}
    >
      <path d={PATHS[name]} />
    </svg>
  );
}

/** Initials drawn by hand in chalk; any other is set in type. */
const CHALK: Record<string, string> = {
  D: 'M12 9.5v10M12 9.7c6.2-.6 9.4 1.6 9.3 4.9-.1 3.4-3.2 5.4-9.1 4.9',
};

/** The mark: with study mode a board with the initial, in the colours of the skin; else the brand's own. */
export function BrandMark({ size = 26 }: { size?: number }) {
  if (!PRODUCT.modes.includes('study')) return <img class="brand-mark" src={MARK_URI} width={size} height={size} alt="" />;
  const initial = DISPLAY.charAt(0);
  return (
    <svg class="brand-mark" width={size} height={size} viewBox="0 0 32 32" aria-hidden="true">
      <rect x="1" y="2" width="30" height="25" rx="4" fill="var(--mark-frame, #6B4F37)" />
      <rect x="3.5" y="4.5" width="25" height="20" rx="2" fill="var(--mark-board, #15251F)" />
      {CHALK[initial] ? (
        <path d={CHALK[initial]} fill="none" stroke="var(--mark-d, #F7D16C)" stroke-width="2.3" stroke-linecap="round" />
      ) : (
        <text x="16" y="20" text-anchor="middle" font-size="15" font-weight="700" fill="var(--mark-d, #F7D16C)">
          {initial}
        </text>
      )}
      <rect class="brand-mark-ledge" x="4" y="27" width="24" height="2.4" rx="1.2" fill="var(--mark-frame, #6B4F37)" />
      <rect class="brand-mark-chalk" x="19" y="25.6" width="6" height="1.6" rx="0.8" fill="var(--mark-chalk, #F5F1E8)" />
    </svg>
  );
}
