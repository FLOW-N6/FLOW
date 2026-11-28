import type { ReactNode } from "react";

type SvgProps = { children: ReactNode; size?: number; strokeWidth?: number; viewBox?: string; className?: string };

export function Svg({ children, size, strokeWidth = 1.8, viewBox = "0 0 24 24", className }: SvgProps) {
  return (
    <svg
      className={className}
      width={size}
      height={size}
      viewBox={viewBox}
      fill="none"
      stroke="currentColor"
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      {children}
    </svg>
  );
}

const PATHS: Record<string, ReactNode> = {
  basemap: (
    <>
      <path d="M9 4 3 6.5V20l6-2.5 6 2.5 6-2.5V4l-6 2.5L9 4Z" />
      <path d="M9 4v13.5M15 6.5V20" />
    </>
  ),
  data: (
    <>
      <path d="M4 8.5 12 4l8 4.5-8 4.5L4 8.5Z" />
      <path d="M4 8.5V16l8 4 8-4V8.5" />
    </>
  ),
  timeline: (
    <>
      <path d="M4 18h16" />
      <path d="m5 15 4-4 4 2 6-6" />
      <circle cx="5" cy="15" fill="currentColor" r="1" stroke="none" />
      <circle cx="9" cy="11" fill="currentColor" r="1" stroke="none" />
      <circle cx="13" cy="13" fill="currentColor" r="1" stroke="none" />
      <circle cx="19" cy="7" fill="currentColor" r="1" stroke="none" />
    </>
  ),
  reports: (
    <>
      <path d="M7 3.5h7l4 4V20a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 6 20V5A1.5 1.5 0 0 1 7.5 3.5Z" />
      <path d="M14 3.5V8h4" />
      <path d="M9 13h6" />
      <path d="M9 17h4.5" />
    </>
  ),
  files: (
    <>
      <path d="M3.5 7a1.5 1.5 0 0 1 1.5-1.5h4l2 2h8a1.5 1.5 0 0 1 1.5 1.5v8A1.5 1.5 0 0 1 19 18.5H5A1.5 1.5 0 0 1 3.5 17V7Z" />
      <path d="M7 12h10M7 15h6" />
    </>
  ),
  relations: (
    <>
      <circle cx="6" cy="7" r="2.5" />
      <circle cx="18" cy="6" r="2.5" />
      <circle cx="12" cy="18" r="2.5" />
      <path d="M8.3 7.9 10.6 16M15.9 7.4l-2.7 8.4M8.5 6.8l7-.6" />
    </>
  ),
  lists: (
    <>
      <path d="M9 6.5h11M9 12h11M9 17.5h11" />
      <path d="m3.5 6.5 1.2 1.2 2.3-2.4M3.5 12l1.2 1.2 2.3-2.4M3.5 17.5l1.2 1.2 2.3-2.4" />
    </>
  ),
  case: <path d="M3.5 8a2 2 0 0 1 2-2H10l2 2h6.5a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2V8Z" />,
  all: (
    <>
      <circle cx="12" cy="12" r="8" />
      <path d="M4.5 12h15" />
      <path d="M12 4a11.5 11.5 0 0 1 0 16" />
      <path d="M12 4a11.5 11.5 0 0 0 0 16" />
    </>
  ),
  communication: <path d="M5 6.5h14A1.5 1.5 0 0 1 20.5 8v7a1.5 1.5 0 0 1-1.5 1.5H10l-4.5 3v-3H5A1.5 1.5 0 0 1 3.5 15V8A1.5 1.5 0 0 1 5 6.5Z" />,
  media: (
    <>
      <rect height="14" rx="2" width="16" x="4" y="5" />
      <circle cx="9" cy="10" r="1.5" />
      <path d="m6.5 17 4.1-4.3 2.8 2.6 2.2-2.3 1.9 4" />
    </>
  ),
  web: (
    <>
      <circle cx="12" cy="12" r="8" />
      <path d="M4 12h16" />
      <path d="M12 4c2.5 2.5 3.5 5.2 3.5 8s-1 5.5-3.5 8c-2.5-2.5-3.5-5.2-3.5-8s1-5.5 3.5-8Z" />
    </>
  ),
  locations: (
    <>
      <path d="M12 20c4-4.6 6-7.6 6-10.5a6 6 0 1 0-12 0C6 12.4 8 15.4 12 20Z" />
      <circle cx="12" cy="9.5" r="2" />
    </>
  ),
  activities: <path d="M3.5 12h4l2.5-6 4 12 2.5-6h4" />,
  documents: (
    <>
      <path d="M7 3.5h7l4 4V20a1.5 1.5 0 0 1-1.5 1.5h-9A1.5 1.5 0 0 1 6 20V5A1.5 1.5 0 0 1 7.5 3.5Z" />
      <path d="M14 3.5V8h4" />
      <path d="M9 12h6" />
      <path d="M9 15.5h6" />
      <path d="M9 19h4" />
    </>
  ),
  technical: (
    <>
      <path d="M12 4.5v3" />
      <path d="M12 16.5V19.5" />
      <path d="m6.3 6.3 2.1 2.1" />
      <path d="m15.6 15.6 2.1 2.1" />
      <path d="M4.5 12h3" />
      <path d="M16.5 12h3" />
      <path d="m6.3 17.7 2.1-2.1" />
      <path d="m15.6 8.4 2.1-2.1" />
      <circle cx="12" cy="12" r="3.5" />
    </>
  ),
  other: (
    <>
      <path d="M5 8.5 12 5l7 3.5-7 3.5-7-3.5Z" />
      <path d="M5 12.5 12 16l7-3.5" />
      <path d="M5 16.5 12 20l7-3.5" />
    </>
  ),
  caretDown: <path d="m7 10 5 5 5-5" />,
  tiles: (
    <>
      <rect x="4" y="4" width="7" height="7" rx="1.5" />
      <rect x="13" y="4" width="7" height="7" rx="1.5" />
      <rect x="4" y="13" width="7" height="7" rx="1.5" />
      <rect x="13" y="13" width="7" height="7" rx="1.5" />
    </>
  ),
  rows: <path d="M4 6.5h16M4 12h16M4 17.5h16" />,
  info: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M12 11v5.5M12 7.6v.2" />
    </>
  ),
  filter: <path d="M4 6h16l-6.5 7.2V19l-3 1.5v-7.3L4 6Z" />,
  columns: (
    <>
      <rect height="15" rx="1" width="5" x="3.5" y="4.5" />
      <rect height="15" rx="1" width="5" x="9.5" y="4.5" />
      <rect height="15" rx="1" width="5" x="15.5" y="4.5" />
    </>
  ),
  download: (
    <>
      <path d="M12 4v10" />
      <path d="m8 10 4 4 4-4" />
      <path d="M5 18.5h14" />
    </>
  ),
  search: (
    <>
      <circle cx="11" cy="11" r="5.5" />
      <path d="m15 15 4 4" />
    </>
  ),
  agent: (
    <>
      <circle cx="10.5" cy="10.5" r="5.5" />
      <path d="m14.5 14.5 5 5" />
      <path d="M10.5 7.6v1.6M10.5 11.8v1.6M7.6 10.5h1.6M11.8 10.5h1.6" />
    </>
  ),
  advanced: (
    <>
      <path d="M8 4.5c-2.6 3.2-2.6 11.8 0 15" />
      <path d="M16 4.5c2.6 3.2 2.6 11.8 0 15" />
      <path d="M10.5 8.5v2.5" />
      <path d="M13.5 8.5v2.5" />
      <path d="M10 15.5h4" />
    </>
  ),
  pin: (
    <>
      <path d="M12 17v5" />
      <path d="M9 4h6l-1.2 5.5 2.7 2.7H7.5l2.7-2.7L9 4z" />
    </>
  ),
  verify: (
    <>
      <path d="M12 3.5 19 6v5.5c0 4.2-2.9 7.6-7 9-4.1-1.4-7-4.8-7-9V6l7-2.5Z" />
      <path d="m8.8 12.2 2.2 2.2 4.2-4.6" />
    </>
  ),
  // Gear (eight teeth), drawn for FLOW.
  settings: (
    <>
      <path d="M9.93 5.31 L10.44 2.93 L13.56 2.93 L14.07 5.31 L15.27 5.81 L17.31 4.49 L19.51 6.69 L18.19 8.73 L18.69 9.93 L21.07 10.44 L21.07 13.56 L18.69 14.07 L18.19 15.27 L19.51 17.31 L17.31 19.51 L15.27 18.19 L14.07 18.69 L13.56 21.07 L10.44 21.07 L9.93 18.69 L8.73 18.19 L6.69 19.51 L4.49 17.31 L5.81 15.27 L5.31 14.07 L2.93 13.56 L2.93 10.44 L5.31 9.93 L5.81 8.73 L4.49 6.69 L6.69 4.49 L8.73 5.81Z" />
      <circle cx="12" cy="12" r="3" />
    </>
  ),
  theme: (
    <>
      <path d="M12 3.5a8.5 8.5 0 1 0 8.5 8.5A6.5 6.5 0 0 1 12 3.5Z" />
    </>
  ),
  language: (
    <>
      <circle cx="12" cy="12" r="8.5" />
      <path d="M3.5 12h17" />
      <path d="M12 3.5c2.3 2.4 3.4 5.2 3.4 8.5s-1.1 6.1-3.4 8.5c-2.3-2.4-3.4-5.2-3.4-8.5s1.1-6.1 3.4-8.5Z" />
    </>
  ),
  thumbSize: (
    <>
      <rect height="5" rx="0.8" width="5" x="4.5" y="9.5" />
      <path d="M5.7 12h2.6" />
      <rect height="7" rx="0.8" width="7" x="12.5" y="6.5" />
      <path d="M15.9 8.7v2.6" />
      <path d="M14.6 10h2.6" />
    </>
  )
};

export function Icon({ name, size, strokeWidth }: { name: keyof typeof PATHS | string; size?: number; strokeWidth?: number }) {
  return (
    <Svg size={size} strokeWidth={strokeWidth}>
      {PATHS[name] ?? null}
    </Svg>
  );
}

export function More() {
  return (
    <svg viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
      <circle cx="5" cy="12" r="1.8" />
      <circle cx="12" cy="12" r="1.8" />
      <circle cx="19" cy="12" r="1.8" />
    </svg>
  );
}

export const TagIcon = () => (
  <Svg size={14} strokeWidth={2}>
    <path d="M20.59 13.41 13.42 20.58a2 2 0 0 1-2.83 0L2 12V2h10l8.59 8.59a2 2 0 0 1 0 2.82z" />
    <line x1="7" x2="7.01" y1="7" y2="7" />
  </Svg>
);

export const FolderIcon = () => (
  <Svg size={14} strokeWidth={2}>
    <path d="M3.5 7a1.5 1.5 0 0 1 1.5-1.5h4l2 2h8a1.5 1.5 0 0 1 1.5 1.5v8A1.5 1.5 0 0 1 19 18.5H5A1.5 1.5 0 0 1 3.5 17V7Z" />
  </Svg>
);

export const CommentIcon = () => (
  <Svg size={14} strokeWidth={2}>
    <path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z" />
  </Svg>
);

export const PrevIcon = () => (
  <Svg size={15} strokeWidth={2}>
    <polyline points="15 18 9 12 15 6" />
  </Svg>
);

export const NextIcon = () => (
  <Svg size={15} strokeWidth={2}>
    <polyline points="9 18 15 12 9 6" />
  </Svg>
);

export const CollapseIcon = () => (
  <Svg size={14} strokeWidth={2}>
    <polyline points="9 6 15 12 9 18" />
    <line x1="20" x2="20" y1="4" y2="20" />
  </Svg>
);

export const DownloadSmall = () => (
  <Svg>
    <path d="M12 4.5v9" />
    <path d="m8.5 10.5 3.5 3.5 3.5-3.5" />
    <path d="M5 18.5h14" />
  </Svg>
);

export const TrashIcon = () => (
  <Svg size={15} strokeWidth={2}>
    <polyline points="3 6 5 6 21 6" />
    <path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6" />
    <path d="M10 11v6M14 11v6" />
    <path d="M9 6V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2" />
  </Svg>
);

export const ChevronRight = () => (
  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round">
    <polyline points="9 6 15 12 9 18" />
  </svg>
);

export const TableCollapseIcon = () => (
  <Svg size={14} strokeWidth={2}>
    <polyline points="15 6 9 12 15 18" />
    <line x1="4" x2="4" y1="4" y2="20" />
  </Svg>
);
