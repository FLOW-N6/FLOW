// State of the FLOW area a component is shown in. The areas stay mounted when another one, or the
// dashboard, is in front, so that forms keep their input; what they do meanwhile is decided here.
import { createContext } from "preact";
import { useContext, useEffect, useRef } from "react";

export interface AreaState {
  /** The area is in front. Hidden areas do not poll. */
  active: boolean;
  /** Increases when typed passwords and unlock keys are to be dropped (change to the dashboard). */
  forget: number;
}

/** Outside FLOW (programs with a window of their own) the area is always in front. */
export const AreaContext = createContext<AreaState>({ active: true, forget: 0 });

/** For `poll({ paused })`: is the area hidden at the moment? */
export function usePaused(): () => boolean {
  const active = useRef(true);
  active.current = useContext(AreaContext).active;
  return useRef(() => !active.current).current;
}

/** Calls `drop` when typed passwords and unlock keys are to be dropped. */
export function useForget(drop: () => void) {
  const { forget } = useContext(AreaContext);
  const seen = useRef(forget);
  const latest = useRef(drop);
  latest.current = drop;
  useEffect(() => {
    if (seen.current === forget) return;
    seen.current = forget;
    latest.current();
  }, [forget]);
}
