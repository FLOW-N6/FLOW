import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "react";
import { Icon } from "../icons";
import { setThemeMode, THEME_MODES, themeMode, useTheme, type ThemeMode } from "../theme";
import { getLang, LANGS, setLang, t, useLang, type Lang } from "../i18n";
import { HelpButton } from "../help/HelpLayer";
import { AboutItem } from "./About";
import { GlobalZoneItem } from "../components/ZonePicker";
import { getZone } from "../format";
import { saveAsDefaults, saveSetting, sharedSettingsEnabled } from "./settings";
import { launcher, type ProcessingSettings } from "./api";
import { applySeedMark, applyStyle, initialStyle, isStyle, STYLES, styleLabel, useSeedMark, type SeedMark, type Style } from "../designs";

// Logo (mark from logo/, without background) as a mask; tinted via `.app-logo`.
const LOGO =
  "url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='190 190 1668 1668'%3E%3Cpath fill-rule='evenodd' d='M988.0 1849.8C892.2 1846.0 797.8 1822.7 703.1 1779.6C683.1 1770.5 628.3 1741.3 617.5 1734.0C615.3 1732.5 607.9 1727.8 601.0 1723.5C584.8 1713.4 574.3 1705.6 573.5 1703.1C572.3 1699.2 585.2 1661.6 594.1 1643.3C618.3 1593.5 666.0 1534.7 695.6 1518.2C698.9 1516.5 706.4 1512.3 712.5 1508.9C771.9 1475.9 838.3 1465.3 957.0 1469.9L973.5 1470.5L973.3 1475.0C973.2 1479.1 967.4 1504.5 961.8 1525.5C945.3 1588.1 921.9 1630.2 887.9 1658.7C879.8 1665.5 878.7 1667.3 881.8 1668.8C889.3 1672.8 928.9 1680.3 965.0 1684.6C983.1 1686.7 1045.1 1687.7 1064.4 1686.1C1173.1 1677.1 1277.7 1638.8 1368.5 1574.7C1413.8 1542.7 1458.3 1504.0 1486.1 1472.5C1490.5 1467.5 1498.8 1458.1 1504.6 1451.5C1544.0 1406.9 1589.6 1331.7 1611.7 1275.0C1614.2 1268.7 1618.1 1258.5 1620.5 1252.5C1639.0 1204.9 1653.4 1142.4 1659.1 1085.7C1666.1 1015.5 1659.0 925.8 1641.4 861.0C1630.3 820.2 1619.7 789.4 1606.6 760.0C1603.5 753.0 1600.8 746.0 1600.4 744.3C1599.8 741.1 1608.0 716.0 1631.5 649.5C1637.3 633.0 1641.9 618.4 1641.8 617.0C1641.5 614.5 1641.5 614.5 1579.7 614.0L1517.9 613.5L1514.2 609.4C1512.2 607.2 1504.0 598.1 1496.1 589.1C1394.9 475.5 1249.2 398.0 1105.1 381.0C1013.3 370.2 921.1 378.3 837.5 404.7C801.2 416.1 782.6 423.7 745.5 442.0C583.1 522.3 461.1 669.9 411.1 846.5C376.6 968.4 377.6 1088.4 414.2 1213.5C431.7 1273.8 461.7 1338.1 495.3 1387.7C509.4 1408.5 511.2 1409.7 512.5 1398.2C513.7 1388.8 519.9 1363.1 522.6 1356.6C524.0 1353.2 526.0 1348.2 527.0 1345.5C542.0 1304.5 598.9 1239.4 660.0 1193.4C680.9 1177.6 717.3 1155.7 733.2 1149.4C768.9 1135.1 796.6 1127.5 833.5 1121.7C853.5 1118.6 853.5 1118.6 1068.0 1118.3C1201.0 1118.1 1283.1 1118.4 1284.0 1118.9C1285.9 1120.2 1284.8 1124.3 1277.0 1145.1C1251.4 1213.2 1219.4 1259.5 1174.5 1293.3C1149.1 1312.4 1136.8 1319.0 1108.5 1328.5C1065.5 1343.0 1047.4 1345.0 958.9 1345.0C896.0 1345.0 873.9 1345.7 853.5 1348.5C816.0 1353.6 812.3 1354.3 791.0 1360.0C749.6 1371.2 721.1 1386.0 689.4 1412.5C660.5 1436.8 617.2 1481.4 591.8 1513.0C562.9 1549.0 533.8 1601.6 520.5 1642.0C514.9 1659.0 514.9 1659.0 503.9 1649.2C437.4 1590.2 376.5 1515.3 331.1 1436.6C290.9 1367.0 257.6 1281.5 241.5 1206.5C240.1 1199.9 238.0 1190.8 236.9 1186.2C233.0 1170.2 228.3 1139.6 225.5 1112.0C224.7 1103.5 223.4 1091.8 222.7 1086.0C219.6 1059.0 221.6 962.1 226.0 927.0C234.5 859.5 243.2 820.2 263.6 757.3C302.9 636.5 369.2 526.0 454.9 438.7C558.2 333.6 690.8 256.7 828.0 222.4C902.8 203.7 959.8 197.1 1038.2 198.3C1102.2 199.2 1152.6 205.5 1209.9 219.6C1260.0 231.9 1316.3 252.0 1362.8 274.0C1487.6 333.1 1600.5 429.3 1678.5 543.0C1715.2 596.4 1746.7 655.1 1767.0 708.0C1812.4 826.1 1832.5 945.2 1826.6 1061.0C1816.1 1268.6 1735.9 1452.9 1590.4 1604.5C1430.0 1771.6 1215.8 1858.8 988.0 1849.8ZM538.2 1114.8C539.5 1087.5 551.1 1029.7 562.7 993.0C593.3 896.0 641.6 824.1 710.0 773.7C715.2 769.9 721.1 765.5 723.0 764.1C768.7 729.0 858.6 697.5 933.0 690.5C951.3 688.8 1534.3 688.2 1537.0 690.0C1538.7 691.0 1538.9 690.1 1527.4 721.0C1505.9 778.9 1480.2 822.6 1443.6 863.7C1402.5 909.9 1354.5 938.5 1297.5 950.5C1270.5 956.3 1280.9 956.0 1070.9 956.0C947.6 956.0 873.5 956.4 866.9 957.0C845.6 959.1 790.0 968.5 774.8 972.5C754.5 978.0 751.2 978.9 743.5 981.9C693.5 1000.8 672.9 1011.0 637.0 1034.6C605.7 1055.2 576.5 1081.4 550.0 1112.8C538.2 1126.7 537.7 1126.8 538.2 1114.8Z'/%3E%3C/svg%3E\")";

/** Frame of the start page of each program: name, language, design. */
export { LOGO };

export function Frame({ title, sub, children }: { title: string; sub: string; children: ComponentChildren }) {
  const { mode } = useTheme();
  const lang = useLang();

  useEffect(() => {
    document.title = title;
  }, [title]);


  return (
    <div className="wb-launch">
      <header className="wb-launch__head">
        <span className="app-logo wb-launch__logo" role="img" aria-label="FLOW" style={{ ["--app-logo" as string]: LOGO }} />
        <h1>{title}</h1>
        <span className="wb-launch__sub">{sub}</span>
        <select className="wb-input wb-launch__lang" aria-label={t("Language")} title={t("Language")} value={lang} onChange={(e) => setLang(e.currentTarget.value as Lang)}>
          {LANGS.map((l) => (
            <option key={l.code} value={l.code}>
              {l.label}
            </option>
          ))}
        </select>
        <HelpButton className="wb-launch__theme help-button--launch" />
        <button type="button" className="wb-launch__theme" title={`${t("Color mode")}: ${themeModeLabel(mode)}`} aria-label={`${t("Color mode")}: ${themeModeLabel(mode)}`} onClick={() => setThemeMode(THEME_MODES[(THEME_MODES.indexOf(mode) + 1) % THEME_MODES.length])}>
          <Icon name="theme" size={20} />
        </button>
      </header>
      <main className="wb-launch__main">
        <div className="wb-launch__body">
          <section className="panel wb-launch__panel">{children}</section>
        </div>
      </main>
    </div>
  );
}

/** Switch on FLOW Explore design A1 (styles/a1.css) while the page is open; design as in the viewer. */
export function useA1Skin(title: string): void {
  useEffect(() => {
    document.title = title;
  }, [title]);
  useEffect(() => {
    document.documentElement.dataset.skin = "a1";
    return () => {
      delete document.documentElement.dataset.skin;
    };
  }, []);
}

/** Name of a colour mode in the UI language. */
export function themeModeLabel(mode: ThemeMode): string {
  return mode === "system" ? t("System") : mode === "light" ? t("Light") : t("Dark");
}

/** Menu row "Style": Profesh (plain) or Nice (colours of the logo); works with light and dark. */
export function StyleItem() {
  const [style, setStyle] = useState<Style>(() => (isStyle(document.documentElement.dataset.style) ? (document.documentElement.dataset.style as Style) : initialStyle()));
  return (
    <label className="rail__user-item rail__user-item--select">
      <Icon name="theme" />
      <span>{t("Style")}</span>
      <select
        value={style}
        aria-label={t("Style")}
        title={t("Profesh: plain. Nice: the colors of the logo as highlights. Both work with light and dark.")}
        onChange={(e) => {
          const next = (e.target as HTMLSelectElement).value as Style;
          setStyle(next);
          applyStyle(next);
          saveSetting({ style: next });
        }}
      >
        {STYLES.map((s) => (
          <option key={s} value={s}>
            {styleLabel(s)}
          </option>
        ))}
      </select>
    </label>
  );
}

/** Menu row "Seed mark": show or hide the mark of descriptions that are not yet verified against real data. */
export function SeedMarkItem() {
  const shown = useSeedMark();
  return (
    <label className="rail__user-item rail__user-item--select">
      <Icon name="filter" />
      <span>{t("Seed mark")}</span>
      <select
        value={shown ? "show" : "hide"}
        aria-label={t("Seed mark")}
        title={t("Ported from public sources, not tested against real data")}
        onChange={(e) => {
          const next = (e.target as HTMLSelectElement).value as SeedMark;
          applySeedMark(next);
          saveSetting({ seeds: next });
        }}
      >
        <option value="show">{t("Show")}</option>
        <option value="hide">{t("Hide")}</option>
      </select>
    </label>
  );
}

/**
 * Menu row "Concurrent runs" (FLOW): how many FLOW Process runs this computer starts at the same
 * time; further ones wait in the queue. Automatic follows cores and memory; as a node in network
 * mode the node's slots apply instead (set under "Network mode …").
 */
export function ParallelRunsItem() {
  const [s, setS] = useState<ProcessingSettings | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(() => {
    launcher
      .processingSettings()
      .then(setS)
      .catch(() => undefined);
  }, []);
  if (!s) return null;
  const node = s.network > 0;
  // `""`: not set by the user (the organisation's default applies, otherwise automatic).
  const value = s.parallelRuns == null ? "" : String(s.parallelRuns);
  const fallback = s.default == null || s.default === "auto" ? t("Automatic ({n})", { n: s.auto }) : String(s.default);
  const options = Array.from(new Set([1, 2, 3, 4, 6, 8, 12, 16, ...(typeof s.parallelRuns === "number" ? [s.parallelRuns] : [])])).sort((a, b) => a - b);
  return (
    <>
      <label className="rail__user-item rail__user-item--select">
        <Icon name="settings" />
        <span>{t("Concurrent runs")}</span>
        <select
          value={value}
          disabled={node}
          aria-label={t("Concurrent runs")}
          title={
            node
              ? t("This computer works as a node: its slots under “Network mode …” apply ({n}).", { n: s.network })
              : t("How many FLOW Process runs start at the same time; further ones wait. Automatic: by cores and memory of this computer ({cores} cores). Each run gets its share of the cores.", { cores: s.cores })
          }
          onChange={(e) => {
            const v = (e.target as HTMLSelectElement).value;
            setErr(null);
            launcher
              .saveProcessingSettings(v === "" ? null : v === "auto" ? "auto" : Number(v))
              .then(setS)
              .catch((x: Error) => setErr(x.message));
          }}
        >
          <option value="">{t("Default: {value}", { value: fallback })}</option>
          <option value="auto">{t("Automatic ({n})", { n: s.auto })}</option>
          {options.map((n) => (
            <option key={n} value={String(n)}>
              {n}
            </option>
          ))}
        </select>
      </label>
      {err ? (
        <div className="rail__user-info wb-error" role="status">
          {err}
        </div>
      ) : null}
    </>
  );
}

/** Menu row "Color mode": follow the operating system, or light/dark fixed. */
export function ThemeModeItem() {
  const { mode } = useTheme();
  return (
    <label className="rail__user-item rail__user-item--select">
      <Icon name="theme" />
      <span>{t("Color mode")}</span>
      <select value={mode} aria-label={t("Color mode")} title={t("System: follows the light or dark mode of the operating system")} onChange={(e) => setThemeMode((e.target as HTMLSelectElement).value as ThemeMode)}>
        {THEME_MODES.map((m) => (
          <option key={m} value={m}>
            {themeModeLabel(m)}
          </option>
        ))}
      </select>
    </label>
  );
}

/** Gear with design and language; `menuStyle` sets the position of the menu (it is `position: fixed`). */
export function SettingsMenu({ title, info, className, activeClass, menuStyle, extra, rows }: { title: string; info?: string; className: string; activeClass: string; menuStyle: Record<string, number>; extra?: Array<{ label: string; onClick: () => void }>; rows?: ComponentChildren }) {
  const [menu, setMenu] = useState(false);
  const button = useRef<HTMLButtonElement>(null);
  const menuRef = useRef<HTMLDivElement>(null);
  const lang = useLang();
  useEffect(() => {
    if (!menu) return;
    const close = (e: MouseEvent) => {
      if (!menuRef.current?.contains(e.target as Node) && !button.current?.contains(e.target as Node)) setMenu(false);
    };
    const key = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      setMenu(false);
      button.current?.focus();
    };
    window.addEventListener("mousedown", close);
    window.addEventListener("keydown", key);
    // A dialog of settings (selects and buttons): the keyboard starts at its first control.
    menuRef.current?.querySelector<HTMLElement>("select, button, input")?.focus();
    return () => {
      window.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", key);
    };
  }, [menu]);
  return (
    <>
      <button ref={button} type="button" className={menu ? `${className} ${activeClass}` : className} aria-label={t("Settings")} aria-haspopup="dialog" aria-expanded={menu} title={t("Settings")} onClick={() => setMenu(!menu)}>
        <span className="rail__artifact-glyph">
          <Icon name="settings" />
        </span>
      </button>
      {menu ? (
        <div ref={menuRef} className="rail__user-menu" role="dialog" aria-label={t("Settings")} style={menuStyle}>
          <div className="rail__user-header">
            <strong>{t("Settings")}</strong>
            <span>{title}</span>
          </div>
          <ThemeModeItem />
          <StyleItem />
          <label className="rail__user-item rail__user-item--select">
            <Icon name="language" />
            <span>{t("Language")}</span>
            <select value={lang} aria-label={t("Language")} onChange={(e) => setLang((e.target as HTMLSelectElement).value as Lang)}>
              {LANGS.map((l) => (
                <option key={l.code} value={l.code}>
                  {l.label}
                </option>
              ))}
            </select>
          </label>
          <GlobalZoneItem />
          {rows}
          {(extra ?? []).map((x) => (
            <button
              key={x.label}
              type="button"
             
              className="rail__user-item"
              onClick={() => {
                setMenu(false);
                x.onClick();
              }}
            >
              <Icon name="settings" />
              <span>{x.label}</span>
            </button>
          ))}
          <SaveDefaultsItem />
          <AboutItem onOpen={() => setMenu(false)} />
          {info ? <div className="rail__user-info">{info}</div> : null}
        </div>
      ) : null}
    </>
  );
}

/**
 * Menu item "Override default settings" (ADR 0062): the currently visible values
 * (language, color mode, style, design, density, seed mark; the server adds the FLOW start view and
 * the chosen concurrent runs) become the defaults next to the program – for everyone who starts it
 * from there, as long as they change nothing themselves. Only with a local server.
 */
export function SaveDefaultsItem() {
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  if (!sharedSettingsEnabled()) return null;
  const save = () => {
    if (!window.confirm(t("Save the current settings as the default for this program? They apply to everyone who starts it from here and has not changed them."))) return;
    const d = document.documentElement.dataset;
    void saveAsDefaults({ lang: getLang(), theme: themeMode(), design: d.design, density: d.density, style: d.style, seeds: d.seedMark, zone: getZone() })
      .then((path) => setMsg({ ok: true, text: t("Saved to {path}", { path }) }))
      .catch((e: Error) => setMsg({ ok: false, text: e.message }));
  };
  return (
    <>
      <button type="button" className="rail__user-item" title={t("Save the current settings to flown6-defaults.json next to the program")} onClick={save}>
        <Icon name="download" />
        <span>{t("Overwrite default settings")}</span>
      </button>
      {msg ? (
        <div className={msg.ok ? "rail__user-info" : "rail__user-info wb-error"} role="status">
          {msg.text}
        </div>
      ) : null}
    </>
  );
}
