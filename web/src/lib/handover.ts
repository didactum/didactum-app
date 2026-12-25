export interface Arrival {
  id: string;
  slug?: string;
  version: number;
  title?: string;
  kind?: string;
  fromTurn: boolean;
  /** Written by a background build for `conversationId`, not asked for this instant. */
  background?: boolean;
  conversationId?: string;
  /** The step after the board the learner just answered. */
  next?: boolean;
}

export interface PaneFacts {
  view: 'library' | 'draft' | 'graph' | 'sheet' | 'stage' | 'source' | 'review' | 'cast';
  openId: string | null;
  openSlug: string | null;
  inUse: boolean;
  casting: boolean;
  typing: boolean;
  followedInTurn: string | null;
  conversationId?: string | null;
}

export function decideHandover(pane: PaneFacts, a: Arrival): 'follow' | 'hold' {
  if (pane.view === 'review' || pane.view === 'source' || pane.view === 'cast' || pane.casting || pane.typing) {
    return 'hold';
  }
  // Another chat's lesson, or one arriving over the learner's live sheet, waits to be opened.
  if (a.background && (a.conversationId !== pane.conversationId || pane.view === 'sheet')) return 'hold';
  if (pane.view === 'library' || pane.view === 'draft' || pane.view === 'graph' || pane.view === 'sheet') {
    return 'follow';
  }
  if (a.id === pane.openId || (a.slug !== undefined && a.slug === pane.openSlug)) {
    return pane.inUse ? 'hold' : 'follow';
  }
  return a.fromTurn && !pane.inUse && pane.followedInTurn === null ? 'follow' : 'hold';
}
