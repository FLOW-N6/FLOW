// flown6-whisper: Whisper (whisper.cpp/ggml) as a helper process of FLOW (ADR 0084).
//
// The process loads one model once and then answers requests on stdin/stdout, so that a crash of
// a graphics driver cannot take FLOW down and FLOW itself needs no C++ toolchain. The decisions
// (pieces, language gate, temperature fallback, flags) stay in FLOW (crates/flown6-ai/src/local);
// this program only computes.
//
//   flown6-whisper --version            "whisper.cpp <version>" and the loaded backends
//   flown6-whisper --devices            JSON: {"version", "devices": [{"name","description","type"}]}
//   flown6-whisper --model <file> [--cpu] [--threads <n>]
//       first line on stdout: {"ready":true, "version", "gpu": "<description>"|null, "system"}
//       then per request one JSON line on stdin, followed by <samples> × f32 little endian
//       (16 kHz mono), answer one JSON line:
//         {"op":"detect","samples":N}
//             → {"language":"de","prob":0.98}
//         {"op":"decode","samples":N,"language":"de","temperature":0.0}
//             → {"text":"…","avg_logprob":-0.21,"no_speech_prob":0.01,"tokens":12}
//       errors: {"error":"…"}; end of input ends the program.
//
// Backends (CPU variants, Vulkan, Metal) are separate libraries next to this program
// (GGML_BACKEND_DL); a missing Vulkan driver only means: computed on the CPU.

#include "whisper.h"
#include "ggml-backend.h"

#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <vector>

#ifdef _WIN32
#include <fcntl.h>
#include <io.h>
#endif

static std::string json_escape(const char* s) {
    std::string o;
    for (const unsigned char* p = (const unsigned char*)s; p && *p; ++p) {
        switch (*p) {
            case '"': o += "\\\""; break;
            case '\\': o += "\\\\"; break;
            case '\n': o += "\\n"; break;
            case '\r': o += "\\r"; break;
            case '\t': o += "\\t"; break;
            default:
                if (*p < 0x20) {
                    char b[8];
                    snprintf(b, sizeof b, "\\u%04x", *p);
                    o += b;
                } else {
                    o += (char)*p;
                }
        }
    }
    return o;
}

// Minimal reader for the flat request objects above (string and number values only).
static bool json_get(const std::string& line, const char* key, std::string& out) {
    std::string k = std::string("\"") + key + "\"";
    size_t i = line.find(k);
    if (i == std::string::npos) return false;
    i = line.find(':', i + k.size());
    if (i == std::string::npos) return false;
    ++i;
    while (i < line.size() && (line[i] == ' ' || line[i] == '\t')) ++i;
    if (i >= line.size()) return false;
    if (line[i] == '"') {
        size_t j = ++i;
        while (j < line.size() && line[j] != '"') j += (line[j] == '\\') ? 2 : 1;
        out = line.substr(i, j - i);
        return true;
    }
    size_t j = i;
    while (j < line.size() && line[j] != ',' && line[j] != '}' && line[j] != ' ') ++j;
    out = line.substr(i, j - i);
    return true;
}

static void reply(const std::string& s) {
    fwrite(s.data(), 1, s.size(), stdout);
    fputc('\n', stdout);
    fflush(stdout);
}

static void reply_error(const std::string& msg) {
    reply("{\"error\":\"" + json_escape(msg.c_str()) + "\"}");
}

static const char* dev_type(enum ggml_backend_dev_type t) {
    switch (t) {
        case GGML_BACKEND_DEVICE_TYPE_CPU: return "cpu";
        case GGML_BACKEND_DEVICE_TYPE_GPU: return "gpu";
        case GGML_BACKEND_DEVICE_TYPE_IGPU: return "igpu";
        default: return "other";
    }
}

static bool is_gpu(enum ggml_backend_dev_type t) {
    return t == GGML_BACKEND_DEVICE_TYPE_GPU || t == GGML_BACKEND_DEVICE_TYPE_IGPU;
}

static std::string devices_json() {
    std::string o = "[";
    for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
        ggml_backend_dev_t d = ggml_backend_dev_get(i);
        if (i) o += ",";
        o += "{\"name\":\"" + json_escape(ggml_backend_dev_name(d)) + "\",\"description\":\"" +
             json_escape(ggml_backend_dev_description(d)) + "\",\"type\":\"" +
             dev_type(ggml_backend_dev_type(d)) + "\"}";
    }
    return o + "]";
}

// Description of the first graphics device (the one whisper.cpp takes with gpu_device = 0).
static std::string first_gpu() {
    for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
        ggml_backend_dev_t d = ggml_backend_dev_get(i);
        if (is_gpu(ggml_backend_dev_type(d))) {
            return std::string(ggml_backend_dev_name(d)) + ": " + ggml_backend_dev_description(d);
        }
    }
    return "";
}

static void quiet_log(enum ggml_log_level level, const char* text, void*) {
    if (level >= GGML_LOG_LEVEL_WARN || getenv("FLOWN6_AI_DEBUG")) fputs(text, stderr);
}

static bool read_samples(size_t n, std::vector<float>& pcm) {
    pcm.resize(n);
    size_t got = 0;
    while (got < n) {
        size_t r = fread(pcm.data() + got, sizeof(float), n - got, stdin);
        if (r == 0) return false;
        got += r;
    }
    for (float& v : pcm) {
        if (!std::isfinite(v)) v = 0.0f;
    }
    return true;
}

int main(int argc, char** argv) {
#ifdef _WIN32
    _setmode(_fileno(stdin), _O_BINARY);
    _setmode(_fileno(stdout), _O_BINARY);
#endif
    whisper_log_set(quiet_log, nullptr);
    ggml_log_set(quiet_log, nullptr);
    // Backends next to the program (GGML_BACKEND_DL); without them only what is linked in.
    ggml_backend_load_all();

    const char* model = nullptr;
    bool cpu = false;
    int threads = 0;
    for (int i = 1; i < argc; ++i) {
        std::string a = argv[i];
        if (a == "--version") {
            std::string backends;
            for (size_t r = 0; r < ggml_backend_reg_count(); ++r) {
                if (r) backends += ", ";
                backends += ggml_backend_reg_name(ggml_backend_reg_get(r));
            }
            printf("whisper.cpp %s (%s)\n", whisper_version(), backends.c_str());
            return 0;
        } else if (a == "--devices") {
            printf("{\"version\":\"%s\",\"devices\":%s}\n", whisper_version(), devices_json().c_str());
            return 0;
        } else if (a == "--model" && i + 1 < argc) {
            model = argv[++i];
        } else if (a == "--cpu") {
            cpu = true;
        } else if (a == "--threads" && i + 1 < argc) {
            threads = atoi(argv[++i]);
        } else {
            fprintf(stderr, "unknown argument: %s\n", a.c_str());
            return 2;
        }
    }
    if (!model) {
        fprintf(stderr, "usage: flown6-whisper --version | --devices | --model <file> [--cpu] [--threads <n>]\n");
        return 2;
    }
    if (threads <= 0) {
        // About the physical cores: ggml slows down a lot with more threads than cores
        // (measured on 16 cores/32 threads: 16 threads 22 s, 32 threads 134 s for the same piece).
        unsigned hw = std::thread::hardware_concurrency();
        threads = hw >= 2 ? (int)(hw / 2) : 1;
        if (threads > 16) threads = 16;
    }

    whisper_context_params cp = whisper_context_default_params();
    std::string gpu = cpu ? "" : first_gpu();
    cp.use_gpu = !gpu.empty();
    cp.gpu_device = 0;
    cp.flash_attn = false;  // same arithmetic on every backend
    whisper_context* ctx = whisper_init_from_file_with_params(model, cp);
    if (!ctx) {
        reply_error(std::string("model could not be loaded: ") + model);
        return 3;
    }
    whisper_state* state = whisper_init_state(ctx);
    if (!state) {
        reply_error("no state");
        return 3;
    }
    reply(std::string("{\"ready\":true,\"version\":\"") + whisper_version() + "\",\"gpu\":" +
          (gpu.empty() ? std::string("null") : "\"" + json_escape(gpu.c_str()) + "\"") +
          ",\"threads\":" + std::to_string(threads) + ",\"system\":\"" +
          json_escape(whisper_print_system_info()) + "\"}");

    const int n_lang = whisper_lang_max_id() + 1;
    std::vector<float> probs(n_lang);
    std::vector<float> pcm;
    std::string line;
    int c;
    for (;;) {
        line.clear();
        while ((c = fgetc(stdin)) != EOF && c != '\n') line += (char)c;
        if (c == EOF && line.empty()) break;
        std::string op, v;
        size_t n = 0;
        json_get(line, "op", op);
        if (json_get(line, "samples", v)) n = (size_t)strtoull(v.c_str(), nullptr, 10);
        if (n > 16000u * 60u * 10u) {
            reply_error("too many samples");
            break;
        }
        if (!read_samples(n, pcm)) break;
        if (pcm.size() < 1600) pcm.resize(1600, 0.0f);  // at least 0.1 s

        if (op == "detect") {
            if (whisper_pcm_to_mel_with_state(ctx, state, pcm.data(), (int)pcm.size(), threads) != 0) {
                reply_error("mel");
                continue;
            }
            int id = whisper_lang_auto_detect_with_state(ctx, state, 0, threads, probs.data());
            if (id < 0) {
                reply_error("language detection failed");
                continue;
            }
            char b[96];
            snprintf(b, sizeof b, "{\"language\":\"%s\",\"prob\":%.6f}", whisper_lang_str(id), probs[id]);
            reply(b);
        } else if (op == "decode") {
            std::string lang, temp;
            json_get(line, "language", lang);
            double t = json_get(line, "temperature", temp) ? atof(temp.c_str()) : 0.0;
            whisper_full_params p = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
            p.n_threads = threads;
            p.language = lang.empty() ? "auto" : lang.c_str();
            p.detect_language = false;
            p.translate = false;
            p.no_context = true;
            p.no_timestamps = true;
            p.single_segment = true;
            p.suppress_blank = true;
            p.suppress_nst = true;
            p.temperature = (float)t;
            p.temperature_inc = 0.0f;  // the fallback is decided by FLOW
            p.greedy.best_of = 1;
            p.entropy_thold = 1e9f;    // never skip or retry inside whisper.cpp
            p.logprob_thold = -1e9f;
            p.no_speech_thold = 1e9f;
            p.print_progress = false;
            p.print_realtime = false;
            p.print_timestamps = false;
            p.print_special = false;
            // Sampling (t > 0) uses the random generator of the state: a fresh state gives the
            // same result for the same input, whatever was decoded before.
            whisper_state* st = state;
            if (t > 0.0) st = whisper_init_state(ctx);
            if (!st || whisper_full_with_state(ctx, st, p, pcm.data(), (int)pcm.size()) != 0) {
                if (st && st != state) whisper_free_state(st);
                reply_error("decoding failed");
                continue;
            }
            std::string text;
            double sum = 0.0;
            int tokens = 0;
            float no_speech = NAN;
            const whisper_token eot = whisper_token_eot(ctx);
            int ns = whisper_full_n_segments_from_state(st);
            for (int s = 0; s < ns; ++s) {
                text += whisper_full_get_segment_text_from_state(st, s);
                if (s == 0) no_speech = whisper_full_get_segment_no_speech_prob_from_state(st, s);
                int nt = whisper_full_n_tokens_from_state(st, s);
                for (int k = 0; k < nt; ++k) {
                    whisper_token_data d = whisper_full_get_token_data_from_state(st, s, k);
                    if (d.id >= eot) continue;  // special tokens
                    sum += d.plog;
                    ++tokens;
                }
            }
            if (st != state) whisper_free_state(st);
            char b[160];
            std::string out = "{\"text\":\"" + json_escape(text.c_str()) + "\"";
            snprintf(b, sizeof b, ",\"avg_logprob\":%.6f,\"tokens\":%d", tokens ? sum / tokens : 0.0, tokens);
            out += b;
            if (std::isfinite(no_speech)) {
                snprintf(b, sizeof b, ",\"no_speech_prob\":%.6f", no_speech);
                out += b;
            }
            reply(out + "}");
        } else {
            reply_error("unknown op");
        }
    }
    whisper_free_state(state);
    whisper_free(ctx);
    return 0;
}
