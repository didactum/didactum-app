export interface Arrival {
  id: string;
  slug?: string;
  version: number;
  title?: string;
  kind?: string;
  fromTurn: boolean;
}

export interface PaneFacts {
  view: 'library' | 'draft' | 'graph' | 'sheet' | 'stage' | 'source' | 'review' | 'cast';
  openId: string | null;
  openSlug: string | null;
  inUse: boolean;
  casting: boolean;
  typing: boolean;
  followedInTurn: string | null;
}

export function decideHandover(pane: PaneFacts, a: Arrival): 'follow' | 'hold' {
  if (pane.view === 'review' || pane.view === 'source' || pane.view === 'cast' || pane.casting || pane.typing) {
    return 'hold';
  }
  if (pane.view === 'library' || pane.view === 'draft' || pane.view === 'graph' || pane.view === 'sheet') {
    return 'follow';
  }
  if (a.id === pane.openId || (a.slug !== undefined && a.slug === pane.openSlug)) {
    return pane.inUse ? 'hold' : 'follow';
  }
  return a.fromTurn && !pane.inUse && pane.followedInTurn === null ? 'follow' : 'hold';
}
