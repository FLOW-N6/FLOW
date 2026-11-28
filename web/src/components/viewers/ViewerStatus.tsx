// Loading and empty state of the media viewers.
import { Spinner, useDelayed } from "../Busy";

export function ViewerLoading({ label }: { label: string }) {
  // Same delay as everywhere (components/Busy.tsx): fast previews do not flash a spinner.
  const shown = useDelayed(true);
  return (
    <div className="empty-box empty-box--loading" role="status" aria-live="polite" aria-busy="true">
      {shown ? (
        <>
          <Spinner size="md" />
          <span>{label}</span>
        </>
      ) : null}
    </div>
  );
}

export function ViewerEmpty({ label }: { label: string }) {
  return <div className="empty-box">{label}</div>;
}
