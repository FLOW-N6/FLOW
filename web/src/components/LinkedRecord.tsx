// Opens the record a link points to (`#r=<record_key>`, see `recordLink.ts`) in a panel over
// the current view, whatever view and filters are active: when the page opens with such an
// address, when a record is opened as a link (`openLinkedRecord`), and when Back/Forward reach
// an entry whose record no view has open any more (`urlState.ts`, decision R9).
import { useEffect, useRef, useState } from "react";
import { api } from "../adapter";
import { t } from "../i18n";
import { clearLinkedRecord, linkedRecordKey, OPEN_RECORD_EVENT } from "../recordLink";
import { useApp } from "../state";
import { RecordViewer } from "./RecordViewer";

export function LinkedRecord() {
  const { toast } = useApp();
  const [id, setId] = useState<number | null>(null);
  const seqRef = useRef(0);
  /** Record key of the open panel. */
  const keyRef = useRef<string | null>(null);
  useEffect(() => {
    let alive = true;
    const open = (key: string | null) => {
      const seq = ++seqRef.current;
      keyRef.current = key;
      if (key === null) {
        setId(null);
        return;
      }
      api.recordByKey(key).then(
        (found) => {
          if (!alive || seq !== seqRef.current) return;
          if (found === null) {
            toast(t("The linked record is not in this case."));
            clearLinkedRecord(key);
          }
          setId(found);
        },
        (e: Error) => alive && seq === seqRef.current && toast(e.message)
      );
    };
    open(linkedRecordKey());
    const onOpen = (e: Event) => open((e as CustomEvent<string | null>).detail ?? null);
    window.addEventListener(OPEN_RECORD_EVENT, onOpen);
    return () => {
      alive = false;
      window.removeEventListener(OPEN_RECORD_EVENT, onOpen);
    };
  }, [toast]);
  if (id === null) return null;
  const close = () => {
    seqRef.current += 1;
    if (keyRef.current !== null) clearLinkedRecord(keyRef.current);
    keyRef.current = null;
    setId(null);
  };
  return (
    <aside className="wb-linked-record" aria-label={t("Linked record")}>
      <RecordViewer id={id} onCollapse={close} />
    </aside>
  );
}
