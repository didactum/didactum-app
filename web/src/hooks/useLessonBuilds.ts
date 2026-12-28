import { useCallback, useEffect, useMemo, useRef, useState } from 'preact/hooks';
import { call, errorText, subscribeEvents } from '../api';
import { notify } from '../components/ui';
import type { LessonBuild } from '../types';

/** Events and list replies race: a view counts only if its row changed, or it moved on within it. */
const isNews = (next: LessonBuild, held: LessonBuild | undefined) =>
  !held || next.rev > held.rev || (next.rev === held.rev && next.tick > held.tick);

export const buildOpen = (b: LessonBuild) => b.state === 'queued' || b.state === 'building' || b.state === 'saving';

/** The lessons being written behind the chat on screen. */
export function useLessonBuilds(conversationId: string | null) {
  const [byId, setById] = useState<Record<string, LessonBuild>>({});
  const asked = useRef(0);

  const apply = useCallback((views: LessonBuild[]) => {
    setById((held) => {
      const fresh = views.filter((v) => v?.id && isNews(v, held[v.id]));
      return fresh.length ? { ...held, ...Object.fromEntries(fresh.map((v) => [v.id, v])) } : held;
    });
  }, []);

  const load = useCallback(() => {
    const ask = ++asked.current;
    if (!conversationId) return;
    void call<LessonBuild[]>('list_lesson_builds', { conversationId }).then(
      (list) => {
        if (ask === asked.current && Array.isArray(list)) apply(list);
      },
      () => {},
    );
  }, [conversationId, apply]);

  useEffect(load, [load]);
  useEffect(() => subscribeEvents({ lessonBuild: (view) => apply([view]), reconnected: load }), [apply, load]);

  // Past the point of cancelling, the reply is the build as it is, not an error.
  const command = useCallback(
    (cmd: 'cancel_lesson_build' | 'retry_lesson_build', id: string) =>
      void call<LessonBuild>(cmd, { id }).then(
        (view) => apply([view]),
        (error) => notify(errorText(error), 'bad'),
      ),
    [apply],
  );
  const cancel = useCallback((id: string) => command('cancel_lesson_build', id), [command]);
  const retry = useCallback((id: string) => command('retry_lesson_build', id), [command]);

  const current = useMemo(
    () => Object.values(byId).filter((b) => b.conversationId === conversationId),
    [byId, conversationId],
  );
  const running = current.find((b) => b.state === 'building' || b.state === 'saving') ?? null;
  return {
    byId,
    current,
    /** The one being written for this chat. */
    running,
    /** The one being written, or the next to start: what the Stage has to show for it. */
    active: running ?? current.find((b) => b.state === 'queued') ?? null,
    anyOpen: Object.values(byId).some(buildOpen),
    cancel,
    retry,
  };
}

export type LessonBuilds = ReturnType<typeof useLessonBuilds>;
