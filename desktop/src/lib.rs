//! The five desktop programs (`flow-explore`, `flow-process`, `flow-identify`, ADR 0009,
//! `flow`, ADR 0014/0020, and `flow-acquire`, ADR 0021):
//! the same UI and the same API as `flowN6 view --app …`, but in their own window (Tauri,
//! the system's web engine) and without a web server. Each program is built with exactly one Cargo
//! feature and contains only its own part of `flown6-view`. The webview talks via the scheme
//! `flown6://` (Windows: `http://flown6.localhost/`), whose requests are answered in-process by the
//! router from `flown6-view`. No port is opened.
//!
//! Portable: if `portable.txt` lies next to the executable, settings, "recently opened" and the
//! webview data stay in the folder `flown6-data/` next to it. If a folder `WebView2/` lies next to it
//! (fixed version of the WebView2 runtime), the app uses it instead of the installed runtime.
//!
//! Usage:  `flow-explore [case.db] [--image <image>] [--catalog <dir>] [--self-test <result-file>]`
//!         `flow-process [--catalog <dir>] [--self-test <result-file> [--self-test-image <image>]]`
//!         `flow-identify [--image <image>] [--catalog <dir>] [--self-test <result-file>]`
//!         `flow [--catalog <dir>] [--node] [--self-test <result-file>]`
//!         `flow-acquire [--catalog <dir>] [--self-test <result-file>]`

#[cfg(any(
    all(feature = "viewer", feature = "processing"),
    all(feature = "viewer", feature = "analyse"),
    all(feature = "viewer", feature = "flow"),
    all(feature = "processing", feature = "analyse"),
    all(feature = "processing", feature = "flow"),
    all(feature = "analyse", feature = "flow"),
    all(feature = "imager", feature = "viewer"),
    all(feature = "imager", feature = "processing"),
    all(feature = "imager", feature = "analyse"),
    all(feature = "imager", feature = "flow"),
))]
compile_error!(
    "Exactly one program per build: --features viewer, processing, analyse, flow or imager (ADR 0009, 0014, 0021)."
);

pub use flown6_view::App;
use flown6_view::ViewOptions;
use flown6_view::launcher::{Hub, HubRef, portable_dir};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use tauri::webview::DownloadEvent;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};

mod diag;

const SCHEME: &str = "flown6";

/// `identifier` from `tauri.conf.json`: name of the data folder (`<local data>/io.github.flow-n6.flow`).
/// For "one window per program", FLOW, FLOW Acquire and FLOW Process append their name to the
/// identifier (see [`run`]); the data folder stays this one for all programs.
const IDENTIFIER: &str = "io.github.flow-n6.flow";

/// Event in the webview when a second start of the program brings files along:
/// `detail = { case: <path> | null, image: <path> | null }`.
const HANDOVER_EVENT: &str = "flown6-handover";

/// Start address of the UI. Windows (WebView2) allows custom schemes only as
/// `http://<scheme>.localhost`; Tauri routes both forms to the same handler.
fn start_url() -> &'static str {
    if cfg!(windows) {
        "http://flown6.localhost/"
    } else {
        "flown6://localhost/"
    }
}

/// May the webview navigate there? Only the own UI (`flown6://…`, or on Windows
/// `http://flown6.localhost/…`) and addresses without network (`about:`, `blob:`, `data:` for embedded
/// previews).
fn internal_url(url: &tauri::Url) -> bool {
    match url.scheme() {
        SCHEME | "about" | "blob" | "data" => true,
        "http" | "https" => url.host_str() == Some("flown6.localhost"),
        _ => false,
    }
}

struct Args {
    /// FLOW as a node without a window (ADR 0034).
    node: bool,
    case: Option<PathBuf>,
    image: Option<PathBuf>,
    catalog: Option<PathBuf>,
    self_test: Option<PathBuf>,
    self_test_image: Option<PathBuf>,
}

const USAGE: &str = "[case.db] [--image <path>] [--catalog <dir>] [--self-test <result-file>] [--self-test-image <path>]

  case.db            case file opened at start (otherwise the case from start-case.txt
                     next to the program, otherwise the case selection)
  --image <path>     image for Processing or FLOW Identify (FLOW passes the image of a case)
  --catalog <dir>    catalog directory (default: FLOWN6_CATALOG)
  --self-test <f>    self-test (CI): result to <f>, then exit
  --node             FLOW only: run as a node in network mode without a window (settings from
                     net.json; pairing code in pairing-code.txt, see `flowN6 node code`)
  -h, --help         this help";

fn program_name() -> String {
    std::env::args_os()
        .next()
        .map(PathBuf::from)
        .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "flowN6".into())
}

enum ArgError {
    Help,
    Unknown(String),
}

/// Reads the arguments after the program name (own ones or those of a second start).
fn parse_from(mut it: impl Iterator<Item = OsString>) -> Result<Args, ArgError> {
    let mut a = Args {
        node: false,
        case: None,
        image: None,
        catalog: None,
        self_test: None,
        self_test_image: None,
    };
    while let Some(arg) = it.next() {
        match arg.to_str() {
            Some("--image") => a.image = it.next().map(PathBuf::from),
            Some("--catalog") => a.catalog = it.next().map(PathBuf::from),
            Some("--self-test") => a.self_test = it.next().map(PathBuf::from),
            Some("--self-test-image") => a.self_test_image = it.next().map(PathBuf::from),
            Some("--node") => a.node = true,
            Some("-h" | "--help") => return Err(ArgError::Help),
            // Do not take unknown options as a case path (otherwise "Could not open case: --foo");
            // an existing file starting with `-` stays a case file.
            Some(f) if f.starts_with('-') && !std::path::Path::new(f).exists() => {
                return Err(ArgError::Unknown(f.to_string()));
            }
            _ => a.case = Some(PathBuf::from(arg)),
        }
    }
    Ok(a)
}

fn parse_args() -> Args {
    match parse_from(std::env::args_os().skip(1)) {
        Ok(mut a) => {
            if a.catalog.is_none() {
                a.catalog = std::env::var_os("FLOWN6_CATALOG").map(PathBuf::from);
            }
            a
        }
        Err(ArgError::Help) => {
            diag::say_out(&format!("Usage: {} {USAGE}", program_name()));
            std::process::exit(0);
        }
        Err(ArgError::Unknown(f)) => {
            flown6_log::warn!(diag::codes::BAD_OPTION);
            diag::say(&format!(
                "Unknown option `{f}`.\nUsage: {} {USAGE}",
                program_name()
            ));
            std::process::exit(1);
        }
    }
}

/// Second start with file arguments (case file, `--image`): script that reports them to the running
/// window as event [`HANDOVER_EVENT`]. Relative paths are resolved from the working folder of the
/// second start. Without a file argument (or with unreadable arguments) `None`: the window only comes
/// to the front.
fn handover_script(argv: Vec<String>, cwd: &str) -> Option<String> {
    let a = parse_from(argv.into_iter().skip(1).map(OsString::from)).ok()?;
    if a.case.is_none() && a.image.is_none() {
        return None;
    }
    let js = |p: Option<PathBuf>| match p {
        Some(p) => format!(
            "{:?}",
            std::path::Path::new(cwd).join(p).display().to_string()
        ),
        None => "null".into(),
    };
    Some(format!(
        "window.dispatchEvent(new CustomEvent({HANDOVER_EVENT:?}, {{ detail: {{ case: {}, image: {} }} }}));",
        js(a.case),
        js(a.image)
    ))
}

/// Id of the own "Quit" entry in the macOS menu.
const QUIT_ID: &str = "flown6-quit";

/// Close confirmation while something is running (`busy`: values from `Hub::busy`, plus `request`
/// for a writing request still in flight, e.g. export or verification). Languages as in the UI
/// (`web/src/i18n`, ADR 0066); unknown ones fall back to English (ADR 0062). The system labels the
/// buttons (Yes/No).
fn close_question(lang: &str, program: &str, busy: &[&str]) -> String {
    // [processing, image, live, analyse, other, message with {list} and {program}]
    const TEXTS: &[(&str, [&str; 6])] = &[
        (
            "en",
            [
                "processing run",
                "image acquisition",
                "live acquisition",
                "FLOW Identify session",
                "operation in progress",
                "Still running: {list}.\n\nClosing {program} now will abort it. Quit anyway?",
            ],
        ),
        (
            "de",
            [
                "Processing-Lauf",
                "Image-Erstellung",
                "Live-Sicherung",
                "FLOW-Identify-Sitzung",
                "laufender Vorgang",
                "Es läuft noch: {list}.\n\nWird {program} jetzt geschlossen, bricht das ab. Trotzdem beenden?",
            ],
        ),
        (
            "fr",
            [
                "traitement",
                "création d'image",
                "acquisition en direct",
                "session FLOW Identify",
                "opération en cours",
                "Encore en cours : {list}.\n\nFermer {program} maintenant l'interrompt. Quitter quand même ?",
            ],
        ),
        (
            "it",
            [
                "elaborazione",
                "creazione dell'immagine",
                "acquisizione live",
                "sessione FLOW Identify",
                "operazione in corso",
                "Ancora in corso: {list}.\n\nChiudendo {program} adesso verrà interrotto. Uscire comunque?",
            ],
        ),
        (
            "es",
            [
                "procesamiento",
                "creación de imagen",
                "adquisición en vivo",
                "sesión de FLOW Identify",
                "operación en curso",
                "Aún en curso: {list}.\n\nSi cierra {program} ahora, se interrumpirá. ¿Salir de todos modos?",
            ],
        ),
        (
            "pt",
            [
                "execução de processamento",
                "criação de imagem",
                "aquisição ao vivo",
                "sessão do FLOW Identify",
                "operação em andamento",
                "Ainda em andamento: {list}.\n\nFechar o {program} agora vai interrompê-lo. Sair mesmo assim?",
            ],
        ),
        (
            "nl",
            [
                "verwerkingsrun",
                "image maken",
                "live-acquisitie",
                "FLOW Identify-sessie",
                "bewerking bezig",
                "Nog bezig: {list}.\n\nAls u {program} nu sluit, wordt dit afgebroken. Toch afsluiten?",
            ],
        ),
        (
            "pl",
            [
                "przebieg przetwarzania",
                "tworzenie obrazu",
                "zabezpieczanie na żywo",
                "sesja FLOW Identify",
                "trwająca operacja",
                "Nadal trwa: {list}.\n\nZamknięcie {program} teraz przerwie tę operację. Mimo to zakończyć?",
            ],
        ),
        (
            "tr",
            [
                "işleme çalıştırması",
                "imaj oluşturma",
                "canlı edinim",
                "FLOW Identify oturumu",
                "devam eden işlem",
                "Hâlâ çalışıyor: {list}.\n\n{program} şimdi kapatılırsa bu işlem iptal edilir. Yine de çıkılsın mı?",
            ],
        ),
        (
            "id",
            [
                "proses pemrosesan",
                "pembuatan image",
                "akuisisi langsung",
                "sesi FLOW Identify",
                "operasi yang sedang berjalan",
                "Masih berjalan: {list}.\n\nMenutup {program} sekarang akan membatalkannya. Tetap keluar?",
            ],
        ),
        (
            "vi",
            [
                "lượt xử lý",
                "tạo ảnh đĩa",
                "thu thập trực tiếp",
                "phiên FLOW Identify",
                "thao tác đang chạy",
                "Vẫn đang chạy: {list}.\n\nĐóng {program} bây giờ sẽ hủy thao tác này. Vẫn thoát?",
            ],
        ),
        (
            "ru",
            [
                "обработка",
                "создание образа",
                "сбор данных в реальном времени",
                "сеанс FLOW Identify",
                "выполняемая операция",
                "Ещё выполняется: {list}.\n\nЕсли закрыть {program} сейчас, операция будет прервана. Всё равно выйти?",
            ],
        ),
        (
            "uk",
            [
                "обробка",
                "створення образу",
                "збирання даних наживо",
                "сеанс FLOW Identify",
                "операція, що виконується",
                "Ще виконується: {list}.\n\nЯкщо закрити {program} зараз, операцію буде перервано. Усе одно вийти?",
            ],
        ),
        (
            "ar",
            [
                "تشغيل المعالجة",
                "إنشاء الصورة",
                "الاكتساب المباشر",
                "جلسة FLOW Identify",
                "عملية جارية",
                "لا يزال قيد التشغيل: {list}.\n\nإغلاق {program} الآن سيوقف ذلك. هل تريد الخروج على أي حال؟",
            ],
        ),
        (
            "fa",
            [
                "اجرای پردازش",
                "ایمیج‌گیری",
                "اکتساب زنده",
                "نشست FLOW Identify",
                "عملیات در حال اجرا",
                "هنوز در حال اجراست: {list}.\n\nبستن {program} در این لحظه آن را متوقف می‌کند. با این حال خارج می‌شوید؟",
            ],
        ),
        (
            "ur",
            [
                "پروسیسنگ رن",
                "امیج کی تیاری",
                "لائیو حصول",
                "FLOW Identify سیشن",
                "جاری عمل",
                "ابھی جاری ہے: {list}۔\n\n{program} کو ابھی بند کرنے سے یہ رک جائے گا۔ پھر بھی بند کریں؟",
            ],
        ),
        (
            "hi",
            [
                "प्रोसेसिंग रन",
                "इमेज निर्माण",
                "लाइव अधिग्रहण",
                "FLOW Identify सत्र",
                "चालू कार्रवाई",
                "अभी भी चल रहा है: {list}।\n\n{program} को अभी बंद करने पर यह रुक जाएगा। फिर भी बंद करें?",
            ],
        ),
        (
            "mr",
            [
                "प्रोसेसिंग रन",
                "इमेज तयार करणे",
                "लाइव्ह संपादन",
                "FLOW Identify सत्र",
                "सुरू असलेली क्रिया",
                "अजून सुरू आहे: {list}.\n\n{program} आत्ता बंद केल्यास हे थांबेल. तरीही बाहेर पडायचे?",
            ],
        ),
        (
            "bn",
            [
                "প্রসেসিং রান",
                "ইমেজ তৈরি",
                "লাইভ অধিগ্রহণ",
                "FLOW Identify সেশন",
                "চলমান কাজ",
                "এখনও চলছে: {list}।\n\nএখন {program} বন্ধ করলে এটি বাতিল হবে। তবুও বন্ধ করবেন?",
            ],
        ),
        (
            "te",
            [
                "ప్రాసెసింగ్ రన్",
                "ఇమేజ్ సృష్టి",
                "లైవ్ సేకరణ",
                "FLOW Identify సెషన్",
                "జరుగుతున్న ఆపరేషన్",
                "ఇంకా జరుగుతోంది: {list}.\n\nఇప్పుడు {program}ను మూసివేస్తే ఇది ఆగిపోతుంది. అయినా నిష్క్రమించాలా?",
            ],
        ),
        (
            "ta",
            [
                "செயலாக்க ஓட்டம்",
                "இமேஜ் உருவாக்கம்",
                "நேரடி சேகரிப்பு",
                "FLOW Identify அமர்வு",
                "நடைபெறும் செயல்பாடு",
                "இன்னும் இயங்குகிறது: {list}.\n\n{program}-ஐ இப்போது மூடினால் இது நிறுத்தப்படும். இருந்தாலும் வெளியேறவா?",
            ],
        ),
        (
            "zh-Hans",
            [
                "处理任务",
                "镜像制作",
                "实时取证",
                "FLOW Identify 会话",
                "正在进行的操作",
                "仍在运行：{list}。\n\n现在关闭 {program} 将中止该操作。仍要退出吗？",
            ],
        ),
        (
            "zh-Hant",
            [
                "處理作業",
                "映像檔製作",
                "即時擷取",
                "FLOW Identify 工作階段",
                "進行中的作業",
                "仍在執行：{list}。\n\n現在關閉 {program} 將中止該作業。仍要結束嗎？",
            ],
        ),
        (
            "ja",
            [
                "処理の実行",
                "イメージ作成",
                "ライブ取得",
                "FLOW Identify セッション",
                "実行中の操作",
                "まだ実行中です: {list}。\n\n今 {program} を閉じると中断されます。終了しますか?",
            ],
        ),
        (
            "ko",
            [
                "처리 실행",
                "이미지 생성",
                "라이브 수집",
                "FLOW Identify 세션",
                "진행 중인 작업",
                "아직 실행 중: {list}.\n\n지금 {program}을(를) 닫으면 중단됩니다. 그래도 종료하시겠습니까?",
            ],
        ),
    ];
    let texts = TEXTS
        .iter()
        .find(|(code, _)| *code == lang)
        .unwrap_or(&TEXTS[0])
        .1;
    let kind = |k: &str| match k {
        "processing" => texts[0],
        "image" => texts[1],
        "live" => texts[2],
        "analyse" => texts[3],
        _ => texts[4],
    };
    let list = busy.iter().map(|k| kind(k)).collect::<Vec<_>>().join(", ");
    texts[5]
        .replace("{list}", &list)
        .replace("{program}", program)
}

/// Opens the hub; if the case file is not readable, the program starts with the case selection.
fn open_hub(opts: ViewOptions) -> HubRef {
    match Hub::new(opts.clone()) {
        Ok(h) => h,
        Err(e) => {
            // Case file not readable: start with the case selection instead of aborting.
            flown6_log::report_any!(e);
            flown6_log::warn!(diag::codes::CASE_OPEN_FAILED);
            diag::say(&format!("Could not open case: {e}"));
            let fallback = ViewOptions {
                case: PathBuf::new(),
                image: None,
                ..opts
            };
            match Hub::new(fallback) {
                Ok(h) => h,
                Err(e) => {
                    flown6_log::report_any!(e);
                    diag::fatal(&format!("FLOW could not start: {e}"));
                }
            }
        }
    }
}

/// Slot for hub and router, which are only created in `setup` (`T`: the router from `make`).
fn late<T>(_make: fn(HubRef) -> T) -> Arc<OnceLock<(HubRef, T)>> {
    Arc::new(OnceLock::new())
}

/// Counts a running writing request of the webview until it is answered.
struct InFlight(Arc<AtomicUsize>);

impl InFlight {
    fn new(n: &Arc<AtomicUsize>) -> InFlight {
        n.fetch_add(1, Ordering::SeqCst);
        InFlight(n.clone())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Self-test (CI, acceptance): window invisible; after loading, a script checks that the UI is
/// rendered, the API answers via the own scheme and the routes of the other programs are missing.
/// With `--self-test-image`, Processing does a complete run; with a case file, the Viewer reads
/// artifacts and a thumbnail and downloads a CSV. The result goes to `/__selftest/<result>`; the app
/// writes it to the result file and exits (exit 0 only on `ok`). `theme=` shows the shared theme; if
/// none is set yet, the test sets `dark`, so that the next program shows the value.
const SELF_TEST_SCRIPT: &str = r#"
if (location.pathname === "/") {
  window.addEventListener("load", async () => {
    const APP = __APP__, IMAGE = __IMAGE__, OUT = __OUT__;
    const report = (r) => fetch("/__selftest/" + encodeURIComponent(r));
    const j = async (url, opts) => {
      const r = await fetch(url, opts);
      if (!r.ok && r.status !== 204) throw new Error(url + " → " + r.status + " " + (await r.text()));
      return r.status === 204 ? null : r.json();
    };
    const post = (url, body) => j(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
    const FOREIGN = {
      viewer: ["/api/launcher/run", "/api/launcher/open-viewer", "/api/launcher/analyse", "/api/launcher/start", "/api/launcher/cases/remove"],
      processing: ["/api/launcher/open", "/api/launcher/close", "/api/launcher/analyse", "/api/launcher/start", "/api/launcher/cases/remove"],
      analyse: ["/api/launcher/open", "/api/launcher/close", "/api/launcher/run", "/api/launcher/open-viewer", "/api/launcher/start"],
      // FLOW contains Processing, FLOW Identify and image acquisition (ADR 0020, 0021), but no Viewer.
      flow: ["/api/launcher/open", "/api/launcher/close"],
      imager: ["/api/launcher/open", "/api/launcher/close", "/api/launcher/analyse", "/api/launcher/start"],
    };
    try {
      let ui = false;
      for (let i = 0; i < 100 && !ui; i++) {
        await new Promise((r) => setTimeout(r, 100));
        ui = !!document.querySelector(".wb-launch, .wb-launch__pane, .reader-shell, .hx3");
      }
      if (!ui) throw new Error("UI not rendered");
      const s = await j("/api/launcher/status");
      if (s.app !== APP) throw new Error("program " + s.app + " instead of " + APP);
      for (const url of FOREIGN[APP]) {
        const r = await fetch(url, { method: "POST", headers: { "Content-Type": "application/json" }, body: "{}" });
        if (r.status !== 409 && r.status !== 404 && r.status !== 405) throw new Error("foreign route " + url + " → " + r.status);
      }
      const home = await j("/api/launcher/fs?" + new URLSearchParams({ path: s.roots[0].path }));
      let extra = " app=" + APP + " roots=" + s.roots.length + " home=" + home.entries.length;
      if (APP === "analyse") {
        const c = await j("/api/launcher/analyse/check");
        extra += " agent=" + c.available;
      }
      if (APP === "flow") {
        const p = await j("/api/launcher/programs");
        const cases = await j("/api/launcher/cases");
        const runs = await j("/api/launcher/runs");
        extra += " programs=" + p.programs.filter((x) => x.available).map((x) => x.id).join(",") + " cases=" + cases.total + " runs=" + runs.total + " data=" + (p.dataDir ? "yes" : "no");
      }
      if (APP === "imager" || APP === "flow") {
        const d = await j("/api/launcher/image/devices");
        extra += " devices=" + d.devices.length + " readable=" + d.devices.filter((x) => x.readable).length;
      }
      if (APP === "processing" && IMAGE) {
        const run = await post("/api/launcher/run", { image: IMAGE, outDir: OUT, platforms: ["android"], imageHash: true, extractMedia: true, overwrite: true });
        let job;
        for (;;) {
          job = await j("/api/launcher/jobs/" + run.id);
          if (job.status !== "running") break;
          await new Promise((r) => setTimeout(r, 200));
        }
        if (job.status !== "done") throw new Error("run " + job.status + ": " + job.error);
        extra += " artifacts=" + job.summary.totals.artifacts + " media=" + job.summary.media.copied;
      }
      if (APP === "viewer" && s.open) {
        const meta = await j("/api/meta");
        const arts = await j("/api/artifacts?limit=50");
        const withMedia = arts.rows.find((a) => a.media && a.media.length);
        if (withMedia) {
          const t = await fetch("/media/" + withMedia.media[0].sha256 + "/thumb");
          if (!t.ok) throw new Error("Thumbnail " + t.status);
          extra += " thumb=" + (await t.blob()).size;
        }
        const a = document.createElement("a");
        a.href = "/api/artifacts/export.csv";
        a.download = "artifacts.csv";
        document.body.appendChild(a);
        a.click();
        await new Promise((r) => setTimeout(r, 3000));
        extra += " total=" + arts.total + " case=" + meta.name;
      }
      extra += " theme=" + s.settings.theme;
      if (!s.settings.theme) await post("/api/launcher/settings", { theme: "dark" });
      await report("ok descriptions=" + (s.catalog.descriptions ?? 0) + extra + " ua=" + navigator.userAgent);
    } catch (e) {
      await report("fail " + e);
    }
  });
}
"#;

fn self_test_script(app: App, image: Option<&std::path::Path>, out: &std::path::Path) -> String {
    let js = |p: Option<&std::path::Path>| match p {
        Some(p) => format!("{:?}", p.display().to_string()),
        None => "null".into(),
    };
    SELF_TEST_SCRIPT
        .replace("__APP__", &format!("{:?}", app.as_str()))
        .replace("__IMAGE__", &js(image))
        .replace("__OUT__", &js(Some(out)))
}

fn finish_self_test(file: &std::path::Path, result: &str) -> ! {
    let _ = std::fs::write(file, format!("{result}\n"));
    std::process::exit(if result.starts_with("ok") { 0 } else { 1 });
}

fn percent_decode(s: &str) -> String {
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && let (Some(&h), Some(&l)) = (b.get(i + 1), b.get(i + 2))
            && let (Some(h), Some(l)) = (hex(h), hex(l))
        {
            out.push(h << 4 | l);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Free file name in the target folder: `report.pdf`, `report (2).pdf`, …
fn unique_path(dir: &std::path::Path, name: &std::ffi::OsStr) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let p = std::path::Path::new(name);
    let stem = p.file_stem().unwrap_or(name).to_string_lossy().into_owned();
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    (2..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|c| !c.exists())
        .unwrap_or(first)
}

/// Mark of the logo in one colour (black or white) on transparent, per size: the window icons
/// that follow the Windows theme. Written by `tools/logo-icons.py`.
#[cfg(windows)]
const MONO_ICONS: [(i32, &[u8], &[u8]); 5] = [
    (
        16,
        include_bytes!("../icons/mono-black-16.png"),
        include_bytes!("../icons/mono-white-16.png"),
    ),
    (
        24,
        include_bytes!("../icons/mono-black-24.png"),
        include_bytes!("../icons/mono-white-24.png"),
    ),
    (
        32,
        include_bytes!("../icons/mono-black-32.png"),
        include_bytes!("../icons/mono-white-32.png"),
    ),
    (
        48,
        include_bytes!("../icons/mono-black-48.png"),
        include_bytes!("../icons/mono-white-48.png"),
    ),
    (
        256,
        include_bytes!("../icons/mono-black-256.png"),
        include_bytes!("../icons/mono-white-256.png"),
    ),
];

/// Whether Windows is set to light: `SystemUsesLightTheme` is the taskbar and start menu,
/// `AppsUseLightTheme` the windows (title bar). Missing values (older Windows) count as light.
#[cfg(windows)]
fn windows_light(value: &str) -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide(value);
    let mut data: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: both strings are NUL-terminated, `data` is a DWORD and `size` its length.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&raw mut data).cast(),
            &raw mut size,
        )
    };
    status != 0 || data != 0
}

/// Sets the window icons, each in the size Windows asks for and in the colour that fits the
/// Windows theme: white on a dark taskbar, black on a light one (big icon: taskbar and Alt+Tab,
/// follows the system mode; small icon: title bar, follows the app mode). Called again when the
/// theme changes. The icon of the exe file itself (Explorer, pinned shortcut) cannot change and
/// stays the black mark with a white outline.
///
/// Fallback is the icon resource of the exe (32512, written by `tauri-build`). Tauri itself only
/// sets the small icon, from the first entry of `icon.ico` (16×16), which the taskbar scales up.
#[cfg(windows)]
fn set_window_icons(hwnd: *mut std::ffi::c_void) {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIconFromResourceEx, GetSystemMetrics, ICON_BIG, ICON_SMALL, IMAGE_ICON,
        LR_DEFAULTCOLOR, LR_SHARED, LoadImageW, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON,
        SendMessageW, WM_SETICON,
    };
    /// `IDI_APPLICATION`: the id under which `tauri-build` embeds `icons/icon.ico`.
    const ICON_RESOURCE: usize = 32512;
    /// Icons created so far, by (white, size): made once, they live as long as the program.
    static CREATED: Mutex<Option<HashMap<(bool, i32), isize>>> = Mutex::new(None);
    // SAFETY: plain Win32 calls with a valid window handle; the PNG bytes are static; the resource
    // id is passed as MAKEINTRESOURCE. `LR_SHARED`: the system owns those handles, nothing to free.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        for (kind, cx, cy, light) in [
            (
                ICON_BIG,
                SM_CXICON,
                SM_CYICON,
                windows_light("SystemUsesLightTheme"),
            ),
            (
                ICON_SMALL,
                SM_CXSMICON,
                SM_CYSMICON,
                windows_light("AppsUseLightTheme"),
            ),
        ] {
            let (w, h) = (GetSystemMetrics(cx), GetSystemMetrics(cy));
            let white = !light;
            let mut icon = 0isize;
            if let Ok(mut created) = CREATED.lock() {
                let map = created.get_or_insert_with(HashMap::new);
                icon = *map.entry((white, w)).or_insert_with(|| {
                    // Smallest picture that is at least as large as asked for.
                    let (_, black_png, white_png) = MONO_ICONS
                        .iter()
                        .find(|(size, _, _)| *size >= w)
                        .unwrap_or(&MONO_ICONS[MONO_ICONS.len() - 1]);
                    let png = if white { white_png } else { black_png };
                    CreateIconFromResourceEx(
                        png.as_ptr(),
                        png.len() as u32,
                        1,
                        0x0003_0000,
                        w,
                        h,
                        LR_DEFAULTCOLOR,
                    ) as isize
                });
            }
            if icon == 0 {
                icon = LoadImageW(
                    module,
                    ICON_RESOURCE as *const u16,
                    IMAGE_ICON,
                    w,
                    h,
                    LR_SHARED,
                ) as isize;
            }
            if icon != 0 {
                SendMessageW(hwnd, WM_SETICON, kind as usize, icon);
            }
        }
    }
}

fn reveal(path: &std::path::Path) {
    #[cfg(windows)]
    let r = {
        // explorer.exe parses its command line itself: `/select,"<path>"` must be passed raw,
        // otherwise Rust quotes the whole argument (with spaces in the path) and Explorer only
        // opens "Documents".
        use std::os::windows::process::CommandExt;
        std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn()
    };
    #[cfg(not(windows))]
    let r = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .spawn()
    } else {
        std::process::Command::new("xdg-open")
            .arg(path.parent().unwrap_or(path))
            .spawn()
    };
    if let Err(e) = r {
        flown6_log::report_any!(e);
        flown6_log::warn!(diag::codes::REVEAL_FAILED);
        diag::say(&format!("Saved to {} ({e})", path.display()));
    }
}

/// Starts the program `app` and returns only when the window is closed.
pub fn run(app: App) {
    // macOS: a program started from the Finder gets only /usr/bin:/bin:/usr/sbin:/sbin as PATH, so
    // ffmpeg from Homebrew (or MacPorts) would not be found. Append their folders, after the existing
    // ones; child processes (runs, flowN6) inherit it.
    #[cfg(target_os = "macos")]
    {
        let mut dirs: Vec<std::path::PathBuf> = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/opt/local/bin"] {
            let extra = std::path::PathBuf::from(extra);
            if extra.is_dir() && !dirs.contains(&extra) {
                dirs.push(extra);
            }
        }
        if let Ok(path) = std::env::join_paths(dirs) {
            // SAFETY: first statement of the program, before any other thread exists.
            unsafe { std::env::set_var("PATH", path) };
        }
    }
    // ffmpeg fetched in FLOW (ADR 0074) → FLOWN6_FFMPEG, before any thread.
    flown6_view::tools::apply_env(&ViewOptions::default());
    // Processing child process (ADR 0065): no window, only execute the run.
    if let Some(code) = flown6_view::maybe_run_worker() {
        std::process::exit(code);
    }
    // Diagnostic log (ADR 0090): `<config>/logs/<program>.jsonl`, technical class at most.
    diag::init(app);
    let args = parse_args();
    // FLOW as a node without a window (ADR 0034): the same router, only via TLS in the LAN.
    #[cfg(feature = "flow")]
    if args.node {
        let opts = ViewOptions {
            app,
            catalog: args.catalog.clone(),
            no_open: true,
            ..Default::default()
        };
        if let Err(e) = flown6_view::net::run_node(opts, Default::default(), |v| {
            diag::say(&format!("FLOW Node: {v}"));
        }) {
            flown6_log::report_any!(e);
            flown6_log::error!(diag::codes::NODE_FAILED);
            diag::say(&format!("FLOW Node: {e}"));
            std::process::exit(1);
        }
        return;
    }
    if args.node {
        flown6_log::warn!(diag::codes::BAD_OPTION);
        diag::say("--node exists only in FLOW.");
        std::process::exit(1);
    }
    let window_title = app.title();
    let app_name = app.as_str();
    let portable = portable_dir();

    // Prefer a bundled WebView2 runtime (fixed version) next to the program.
    #[cfg(windows)]
    if std::env::var_os("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER").is_none()
        && let Some(dir) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|p| p.join("WebView2")))
            .filter(|d| d.is_dir())
    {
        // SAFETY: before other threads start; WebView2 reads the variable on creation.
        unsafe { std::env::set_var("WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", dir) };
    }

    // Portable case (ADR 0032): `start-case.txt` next to the Viewer names the case opened when
    // none is given.
    let start_case = if app == App::Viewer && args.case.is_none() {
        flown6_view::portable::start_case()
    } else {
        None
    };
    let opts = ViewOptions {
        app,
        case: args.case.clone().or(start_case).unwrap_or_default(),
        image: args.image.clone(),
        catalog: args.catalog.clone(),
        no_open: true,
        ..Default::default()
    };
    // Hub and router are only created in `setup`, i.e. after the check "is the program already
    // running?": on creation, FLOW's hub re-queues waiting jobs and starts the node – a second start
    // that exits right away must not do that.
    let shared = late(flown6_view::hub_router);
    let self_test: Option<Arc<PathBuf>> = args.self_test.map(Arc::new);
    let script = self_test.as_ref().map(|f| {
        let out = PathBuf::from(format!("{}.case", f.display()));
        self_test_script(app, args.self_test_image.as_deref(), &out)
    });

    if let Some(file) = self_test.clone() {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(60));
            finish_self_test(&file, "timeout");
        });
    }

    // Self-test: downloads go to the result folder instead of the download folder, without file manager.
    let test_downloads = self_test
        .as_ref()
        .map(|f| PathBuf::from(format!("{}.downloads", f.display())));
    let st = self_test.clone();
    let mut context = tauri::generate_context!();
    let mut builder = tauri::Builder::default();
    // One window per program (FLOW, FLOW Acquire, FLOW Process): the second start brings the
    // running window to the front, passes on file arguments and exits. Each program on its own –
    // hence its own identifier (the plugin derives mutex/socket/D-Bus names from it). Not for
    // FLOW Explore and FLOW Identify (FLOW opens a separate window per case) and not in the self-test.
    // Must be the first plugin.
    if self_test.is_none() && matches!(app, App::Flow | App::Imager | App::Processing) {
        context.config_mut().identifier = format!("{IDENTIFIER}.{app_name}");
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            let Some(w) = app.get_webview_window("main") else {
                return;
            };
            let _ = w.unminimize();
            let _ = w.show();
            let _ = w.set_focus();
            if let Some(js) = handover_script(argv, &cwd) {
                let _ = w.eval(js);
            }
        }));
    }
    // macOS: "Quit" (Cmd+Q) in the default menu calls `terminate:` and quits the program bypassing
    // any confirmation. Hence an own entry with the same shortcut that closes the window – which
    // leads via `CloseRequested` to the confirmation below. (Quitting via the Dock stays
    // uncaught.) The code is compiled on all platforms but only effective there.
    if cfg!(target_os = "macos") {
        builder = builder
            .menu(move |h| {
                use tauri::menu::{Menu, MenuItem, MenuItemKind};
                let menu = Menu::default(h)?;
                // The first submenu is the program menu, its last entry "Quit".
                if let Some(MenuItemKind::Submenu(first)) = menu.items()?.into_iter().next() {
                    let items = first.items()?;
                    if matches!(items.last(), Some(MenuItemKind::Predefined(_))) {
                        first.remove_at(items.len() - 1)?;
                        first.append(&MenuItem::with_id(
                            h,
                            QUIT_ID,
                            format!("Quit {window_title}"),
                            true,
                            Some("CmdOrCtrl+Q"),
                        )?)?;
                    }
                }
                Ok(menu)
            })
            .on_menu_event(|app, event| {
                if event.id().as_ref() != QUIT_ID {
                    return;
                }
                match app.get_webview_window("main") {
                    Some(w) => {
                        let _ = w.close();
                    }
                    None => app.exit(0),
                }
            });
    }
    // Writing requests of the webview that are still running (export, verification, …).
    let writes = Arc::new(AtomicUsize::new(0));
    let (close_shared, close_writes, proto_shared) =
        (shared.clone(), writes.clone(), shared.clone());
    let ask_on_close = self_test.is_none();
    let asking = Arc::new(AtomicBool::new(false));
    let app = builder
        // Closing the window while something is running: ask first (the job ends with the process).
        .on_window_event(move |window, event| {
            let tauri::WindowEvent::CloseRequested { api, .. } = event else {
                return;
            };
            if !ask_on_close {
                return;
            }
            let Some((close_hub, _)) = close_shared.get() else {
                return;
            };
            let mut busy = close_hub.busy();
            if close_writes.load(Ordering::SeqCst) > 0 {
                busy.push("request");
            }
            if busy.is_empty() {
                return;
            }
            api.prevent_close();
            // The confirmation is already open (second click on close).
            if asking.swap(true, Ordering::SeqCst) {
                return;
            }
            let question = close_question(&close_hub.ui_lang(), window_title, &busy);
            // Create here (main thread), wait for the answer in a separate thread.
            let dialog = rfd::AsyncMessageDialog::new()
                .set_level(rfd::MessageLevel::Warning)
                .set_title(window_title)
                .set_description(question)
                .set_buttons(rfd::MessageButtons::YesNo)
                .set_parent(window)
                .show();
            let (window, asking) = (window.clone(), asking.clone());
            std::thread::spawn(move || {
                let answer = tauri::async_runtime::block_on(dialog);
                asking.store(false, Ordering::SeqCst);
                if matches!(answer, rfd::MessageDialogResult::Yes) {
                    // `destroy` closes without asking again.
                    let _ = window.destroy();
                }
            });
        })
        .register_asynchronous_uri_scheme_protocol(SCHEME, move |ctx, request, responder| {
            if let Some(file) = &st
                && let Some(rest) = request.uri().path().strip_prefix("/__selftest/")
            {
                // Exit in an orderly way so WebView2 releases its helper processes and files.
                let result = percent_decode(rest);
                let _ = std::fs::write(file.as_path(), format!("{result}\n"));
                responder.respond(tauri::http::Response::new(Vec::new()));
                ctx.app_handle()
                    .exit(if result.starts_with("ok") { 0 } else { 1 });
                return;
            }
            let Some((_, router)) = proto_shared.get() else {
                let mut r = tauri::http::Response::new(Vec::new());
                *r.status_mut() = tauri::http::StatusCode::SERVICE_UNAVAILABLE;
                responder.respond(r);
                return;
            };
            let router = router.clone();
            let method = request.method();
            let in_flight = (method != tauri::http::Method::GET
                && method != tauri::http::Method::HEAD
                && method != tauri::http::Method::OPTIONS)
                .then(|| InFlight::new(&writes));
            tauri::async_runtime::spawn(async move {
                let _in_flight = in_flight;
                responder.respond(flown6_view::inproc::call(router, request).await);
            });
        })
        .setup(move |app| {
            let url = start_url().parse()?;
            let mut w = WebviewWindowBuilder::new(app, "main", WebviewUrl::CustomProtocol(url))
                .title(window_title)
                .inner_size(1360.0, 860.0)
                .min_inner_size(900.0, 600.0)
                .visible(self_test.is_none());
            if let Some(js) = &script {
                w = w.initialization_script(js);
            }
            // The window stays on the own UI: a link in displayed content (e.g. in an HTML
            // preview) must not lead it to a foreign address – that would be a network
            // connection, and the UI would be gone (there is no address bar).
            w = w.on_navigation(internal_url);
            // One folder per program, hence one browser process each: two programs in the same
            // folder share one, and a starting window stays empty while the other is closing
            // (observed on Windows). Language and theme: `/api/launcher/settings`.
            // Not `app_local_data_dir()`: that would depend on the identifier, which can differ per
            // program (see above); the folder stays the same for all.
            let base = match &portable {
                Some(dir) => dir.clone(),
                None => app.path().local_data_dir()?.join(IDENTIFIER),
            };
            let hub = open_hub(opts);
            hub.set_data_dir(base.clone());
            // Before the window: its first request needs the router.
            let _ = shared.set((hub.clone(), flown6_view::hub_router(hub)));
            w = w.data_directory(base.join("webview").join(app_name));
            // Downloads (CSV, reports) land in the user's download folder.
            let test_downloads = test_downloads.clone();
            w = w.on_download(move |webview, event| {
                match event {
                    DownloadEvent::Requested { url, destination } => {
                        let name = destination
                            .file_name()
                            .map(|n| n.to_os_string())
                            .or_else(|| {
                                url.path_segments()
                                    .and_then(|mut s| s.next_back().map(std::ffi::OsString::from))
                            })
                            .unwrap_or_else(|| "download".into());
                        let dir = test_downloads.clone().unwrap_or_else(|| {
                            webview
                                .app_handle()
                                .path()
                                .download_dir()
                                .unwrap_or_else(|_| std::env::temp_dir())
                        });
                        let _ = std::fs::create_dir_all(&dir);
                        *destination = unique_path(&dir, &name);
                    }
                    DownloadEvent::Finished { path, success, .. } => {
                        if let (true, Some(p), None) = (success, path, &test_downloads) {
                            reveal(&p);
                        }
                    }
                    _ => {}
                }
                true
            });
            let window = w.build()?;
            #[cfg(windows)]
            if let Ok(hwnd) = window.hwnd() {
                let hwnd = hwnd.0 as isize;
                set_window_icons(hwnd as _);
                // Windows switches between light and dark while the program runs. The taskbar mode
                // has no event of its own, so the icons are also checked when the window gets focus.
                window.on_window_event(move |event| {
                    if matches!(
                        event,
                        tauri::WindowEvent::ThemeChanged(_) | tauri::WindowEvent::Focused(true)
                    ) {
                        set_window_icons(hwnd as _);
                    }
                });
            }
            #[cfg(not(windows))]
            let _ = window;
            Ok(())
        })
        .build(context);
    match app {
        Ok(app) => app.run(|_, event| {
            if let tauri::RunEvent::Exit = event {
                flown6_view::finish_logs();
            }
        }),
        Err(e) => {
            flown6_log::report_any!(e);
            diag::fatal(&format!("FLOW could not start: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("ok%20a%3Db"), "ok a=b");
        assert_eq!(percent_decode("%C3%A4%zz%4"), "ä%zz%4");
        assert_eq!(percent_decode("ä%"), "ä%");
    }

    #[test]
    fn second_start_hands_over_files() {
        let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(handover_script(argv(&["flow"]), "/tmp"), None);
        assert_eq!(
            handover_script(argv(&["flow", "--catalog", "/k"]), "/tmp"),
            None
        );
        let js = handover_script(argv(&["flow-process", "--image", "/i/a \"b\".dd"]), "/tmp")
            .expect("script");
        assert!(js.contains("\"flown6-handover\""), "{js}");
        assert!(js.contains(r#"case: null, image: "/i/a \"b\".dd""#), "{js}");
        // Relative to the working folder of the second start.
        let js = handover_script(argv(&["flow", "fall.db"]), "/work").expect("script");
        let want = std::path::Path::new("/work").join("fall.db");
        assert!(
            js.contains(&format!(
                "case: {:?}, image: null",
                want.display().to_string()
            )),
            "{js}"
        );
    }

    #[test]
    fn close_question_follows_language() {
        let de = close_question("de", "FLOW Acquire", &["image", "request"]);
        assert!(
            de.starts_with("Es läuft noch: Image-Erstellung, laufender Vorgang."),
            "{de}"
        );
        assert!(de.contains("FLOW Acquire") && de.ends_with("Trotzdem beenden?"));
        let en = close_question("xx", "FLOW", &["processing"]);
        assert!(en.starts_with("Still running: processing run."), "{en}");
        for lang in flown6_view::launcher::LANGS {
            for k in ["processing", "image", "live", "analyse", "request"] {
                let q = close_question(lang, "FLOW", &[k]);
                assert!(
                    !q.contains(": .") && !q.contains('{') && q.contains("FLOW"),
                    "{lang}: {q}"
                );
            }
            // Every UI language has its own text (English only for English).
            assert!(
                *lang == "en" || !close_question(lang, "FLOW", &[]).starts_with("Still running"),
                "{lang}"
            );
        }
    }

    #[test]
    fn navigation_stays_internal() {
        let ok = |s: &str| internal_url(&s.parse().expect("url"));
        assert!(ok("flown6://localhost/"));
        assert!(ok("http://flown6.localhost/api/meta"));
        assert!(ok("about:blank"));
        assert!(ok("about:srcdoc"));
        assert!(ok("blob:flown6://localhost/0b1c"));
        assert!(!ok("https://example.org/"));
        assert!(!ok("http://flown6.localhost.example.org/"));
        assert!(!ok("file:///etc/passwd"));
    }

    #[test]
    fn unique_download_names() {
        let dir = std::env::temp_dir().join(format!("flown6-dl-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let name = std::ffi::OsStr::new("bericht.pdf");
        assert_eq!(unique_path(&dir, name), dir.join("bericht.pdf"));
        let _ = std::fs::write(dir.join("bericht.pdf"), b"x");
        assert_eq!(unique_path(&dir, name), dir.join("bericht (2).pdf"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
