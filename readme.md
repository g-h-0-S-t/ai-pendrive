# AI Pendrive

A portable local-LLM app written entirely in Rust. Browse the Hugging Face catalogue, see whether a model will run on **your** machine (and why), download it, run it through [llamafile](https://github.com/mozilla-ai/llamafile) or `llama-server`, and chat with it. Everything lives in one folder, so it still works from a USB pendrive or external SSD.

**AI Pendrive by Cyberbatman**

Rust does the app: detection, catalogue, analysis, downloads, launching, dashboard and UI. The model itself is run by llamafile / llama.cpp, exactly as before; this project does not contain its own inference engine.

## Quick start

Install Rust from <https://rustup.rs>, then in this folder:

```sh
cargo build --release
```

This produces `target/release/aipendrive-gui` (desktop app) and `target/release/aipendrive` (command line), with `.exe` on Windows. Copy both into the project folder (beside `models/` and `server/`). On Linux you also need the usual desktop libraries (OpenGL and X11 or Wayland).

Get the runtime once: `aipendrive runtime` (or the Setup tab), or follow `server/instructions.txt`.

### Desktop app

| Tab | What it does |
|---|---|
| My system | CPU, RAM, GPU, VRAM, disk; "what if I had different hardware?" |
| Model catalogue | Search Hugging Face, open a model, see a verdict per quantization, download |
| My models | Models on the drive with their verdicts (drag a `.gguf` onto the window) |
| Run & play | Settings, profiles, start/stop, server log, chat playground, web UI |
| Dashboard | The old `status.bat`, live |
| Setup | Folders, runtime, optional Hugging Face token |

### Command line

```sh
aipendrive hw                                   # what this computer has
aipendrive search qwen                          # search the catalogue (--all, --pages N)
aipendrive inspect <owner/model>                # every quantization, with a verdict
aipendrive check <owner/model> Q4_K_M           # the full why / why not
aipendrive check <owner/model> Q4_K_M --vram 12 --ram 32   # another machine
aipendrive download <owner/model> Q4_K_M
aipendrive run models/<folder>/<file>.gguf      # start server, open browser
aipendrive status                               # terminal dashboard
aipendrive bench models/<folder>/<file>.gguf    # measure speed, calibrate estimates
```

## The original four setups

The four `start_*.bat` launchers are now built-in profiles. A test (`crates/core/tests/parity.rs`) checks that each produces the same runtime flags, in the same order, as its batch file.

| Old launcher | New command | Model | ctx / predict / layers / threads |
|---|---|---|---|
| `start_4gb_gpu.bat` | `aipendrive run --profile 4gb` | Qwen3.5 2B Q8_0 | 262144 / 32768 / 999 / 8 |
| `start_6gb_gpu.bat` | `aipendrive run --profile 6gb` | Qwen3.5 4B Q4_K_M | 262144 / 32768 / 999 / 8 |
| `start_8gb_gpu.bat` | `aipendrive run --profile 8gb` | Qwen3.5 9B Q4_K_M | 262144 / 32768 / 999 / 8 |
| `start_no_gpu.bat` | `aipendrive run --profile no_gpu` | Qwen3.5 2B Q4_K_M | 32768 / 2048 / 0 / 4 |
| `status.bat` | `aipendrive status` | | |

`aipendrive profiles` prints the download command for each. The model folders and their `instructions.txt` are unchanged.

For models you pick yourself the defaults are: ctx 32768, predict 4096, all layers that fit, your physical core count, q8_0 KV cache, `--no-mmap`, **agent tools off**.

### Your own profiles

`aipendrive setup` writes `aipendrive.toml`. Edit it, or add a section:

```toml
[profiles.coding]
description = "My coding setup"
model = "models/mymodel/model.gguf"

[profiles.coding.settings]
ctx = 65536
tools = "read_file,grep_search"
```

Settings you leave out take the defaults above. `runtime = "..."` at the top selects another runtime, `models_dir` another model folder.

## How the estimates work

- **Memory:** weights (file size) + KV cache (from the layer and head counts in the model's GGUF header, which is read without downloading the model) + working buffers, compared with free VRAM and RAM.
- **Speed:** memory bandwidth divided by the bytes read per token. RAM bandwidth is measured; GPU bandwidth comes from a table of common cards.
- **Time:** prompt tokens / prompt speed + reply tokens / writing speed. With agent tools on, the first message includes the 19,400-token web UI prompt.
- They are **ranges, not promises**. `aipendrive bench <model>` (server running, same settings) records the real speed on this machine and uses it from then on.
- Architecture support is judged against a list of known llama.cpp architectures; unknown ones are flagged, not blocked.

## Other settings

- `HF_TOKEN`: for gated or private models. `HF_ENDPOINT`: a mirror. `HTTPS_PROXY` is honoured.
- `AIPENDRIVE_ROOT`: use a different project folder.
- Downloads resume and are checked against the Hub's SHA-256. The llamafile download is fetched over HTTPS from its official GitHub release but has no checksum check.


## Context settings

`CTX` is the maximum active context in tokens. It includes the system prompt, chat history, pasted documents/code/logs, tool output, and generated output. A rough English estimate is 1 token ≈ 0.75 words, but code and other languages differ.

The KV cache grows with context length. Llamafile allocates the configured context capacity during initialization, so raising `CTX` can cause an out-of-memory failure before the first prompt.

| `CTX` | Name | Suitable work | Approx. English capacity | 4–8 GB VRAM expectation |
|---:|---|---|---:|---|
| `2048` | 2K | Short chat, small questions | 1,500 words | Easy |
| `4096` | 4K | Basic chat, small code snippets | 3,000 words | Easy |
| `8192` | 8K | Normal technical work and moderate code | 6,000 words | Usually easy |
| `16384` | 16K | Longer coding tasks, medium documents, agent prompts | 12,000 words | Usually practical |
| `32768` | 32K | Large logs, multiple files, RAG chunks | 24,000 words | Model-dependent |
| `65536` | 64K | Long documents/logs and extended coding/agent work | 48,000 words | Practical on 4–8 GB VRAM with q4_0 cache |
| `98304` | 96K | Specialist long-context tasks | 72,000 words | Usually tight on 4–8 GB VRAM |
| `131072` | 128K | Very large documents/repositories | 96,000 words | Often impractical without a smaller model or CPU offload |
| `196608` | 192K | Fallback when 256K fails; large repositories | 144,000 words | Tight on 4–8 GB VRAM; use q4_0 cache |
| `262144` | 256K | Long documents/logs and extended coding/agent work | 192,000 words | Current default; Qwen3.5 native maximum; test each exact profile |

Do not set:

```text
--ctx 0
```

In llama.cpp-family runtimes, `0` commonly asks the runtime to use context metadata from the model. That might be 256K or higher and can cause an immediate allocation failure. Use an explicit value such as:

```text
--ctx 262144
```

If your 256K requirement causes out-of-memory errors, try these in order:

1. Lower the affected `CTX` value (e.g., to `196608`, then `131072`).
2. Reduce the affected `batch` and `ubatch` values from `128` to `64`.
3. Choose a smaller GGUF/model for that profile.
4. Reduce GPU layers only if CPU offload is acceptable.

The KV-cache type defaults to `q4_0` for all profiles to fit 256K on 4–8 GB VRAM. If you lower `CTX` to 64K or below and have spare VRAM, you can try `q8_0` for better quality on the 8 GB profile.

## Generation settings

`PREDICT` is the maximum number of tokens the model may generate in one response or one tool call (for example, one `write_file` call).

`PREDICT` is not extra context. Generated tokens come out of `CTX`. Setting `PREDICT` equal to `CTX` does not add memory; it only lets a stuck model run for a very long time.

If `PREDICT` is too low, large `write_file` calls get cut off mid-string and the server shows: `Failed to parse tool call arguments as JSON`.

| `PREDICT` | Name | Suitable work |
|---:|---|---|
| `4096` | 4K | Short answers and small edits. |
| `8192` | 8K | Medium files (~600–800 lines of code). |
| `16384` | 16K | Large files (~1,200–1,500 lines of code). |
| `32768` | 32K | Very large files. Current default. |
| `65536` | 64K | Only if one single file truly needs it. Slower if it loops. |
| `-1` | Unlimited | Until context is full. Not recommended. |

## Runtime flags

For the `8gb` profile the app produces the equivalent of this command shape:

```bat
llamafile-0.10.5.exe --server -m "MODEL.gguf" --host 127.0.0.1 --port 8080 --jinja -c 262144 -n 32768 -np 1 -ngl 999 -t 8 --flash-attn on --cache-type-k q4_0 --cache-type-v q4_0 --batch-size 128 --ubatch-size 128 --metrics --no-mmap --tools all
```

Exact values depend on `TIER` and the profile or the options you pass.

| Flag | Purpose |
|---|---|
| `--server` | Starts the local HTTP server and bundled web UI. |
| `-m "...gguf"` | Loads the selected external GGUF file. |
| `--host 127.0.0.1` | Restricts direct access to the current machine. |
| `--port 8080` | Sets the HTTP server port. |
| `--jinja` | Applies the model’s GGUF chat template. |
| `-c N` | Sets explicit context capacity. |
| `-n N` | Sets the maximum number of tokens the model can generate in one response or tool call (PREDICT). |
| `-np 1` | Creates one server slot. |
| `-ngl N` | Requests up to N model layers on GPU. Check startup logs for actual layers offloaded. |
| `-t N` | Sets CPU inference threads. |
| `--flash-attn on` | Enables Flash Attention. |
| `--cache-type-k q4_0` | Uses Q4 KV-cache keys rather than FP16. |
| `--cache-type-v q4_0` | Uses Q4 KV-cache values rather than FP16. |
| `--batch-size N` | Prompt processing batch size. |
| `--ubatch-size N` | Prompt processing micro-batch size. |
| `--metrics` | Enables the Prometheus-style `/metrics` endpoint for the dashboard. |
| `--tools all` | Enables all built-in agent tools. Choose a subset with `--tools a,b`. |
| `--no-mmap` | Optional legacy llamafile flag that disables model memory-mapping. |


## USB drives

`--no-mmap` is on by default, as before. It can help with removable media but uses more RAM; if a low-RAM machine runs out of memory with the model on an internal disk, try `--mmap`. Llamafile 0.10.5 rejects `--load-mode none`; do not add it.

Build once per operating system (a Windows `.exe` does not run on macOS or Linux). To carry one drive between systems, give each build its own name, for example `aipendrive-gui-mac`.

## Built-in agent tools

llamafile 0.10.5 bundles built-in agent tools that let the model read, write, and edit files, search content, run shell commands, and get the current time — all from the browser UI at `http://127.0.0.1:8080/`.

The available tools are:

| Tool | Action |
|---|---|
| `read_file` | Read a file's contents. |
| `file_glob_search` | Find files by glob pattern. |
| `grep_search` | Search file contents with a regex. |
| `write_file` | Create or overwrite a file. |
| `edit_file` | Apply a targeted edit to an existing file. |
| `exec_shell_command` | Run a shell command and return output. |
| `get_datetime` | Return the current date and time. |

Tools are **on** in the four original profiles (as before) and **off** for every other model. The app refuses to start with tools on and a non-local host.

> **Security note:** `exec_shell_command` lets the model run any shell command on your machine. Only enable tools for a model you trust, on a machine you can afford to have changed.

The chat playground in the desktop app never sends tools.

## CPU-only notes (from the original launcher)

- The bundled llamafile web UI was measured at about **19,400 prompt tokens per request**, so `CTX` below 32768 failed with "exceeds the available context size". On CPU the first reply can take 10-30 minutes; later ones are much faster because the context is cached.
- Cutting the tool list from 7 to 4 saved only 388 tokens: it does not fix a context error.
- Set threads to the physical core count.
- A quantized V cache (`q4_0`/`q8_0`) needs Flash Attention. To turn it off, switch both caches to `f16` as well.
- KV cache for a Llama-3 class model (28 layers, 8 KV heads, 128 head dim):

| CTX | f16 | q4_0 |
|---:|---:|---:|
| 8192 | 0.88 GB | 0.25 GB |
| 16384 | 1.75 GB | 0.49 GB |
| 32768 | 3.50 GB | 0.98 GB |

## Local API

With the server running, the service is available at:

```text
http://127.0.0.1:8080
```

Common llama.cpp-compatible endpoints include:

| Endpoint | Method | Purpose |
|---|---|---|
| `/health` | `GET` | Readiness/server status. |
| `/props` | `GET` | Server/model properties, when supported. |
| `/metrics` | `GET` | Prometheus-style metrics when launched with `--metrics`. |
| `/v1/models` | `GET` | OpenAI-compatible model list. |
| `/v1/chat/completions` | `POST` | OpenAI-compatible chat completion. |
| `/v1/completions` | `POST` | Raw text completion. |
| `/v1/embeddings` | `POST` | Embeddings endpoint when supported by the model/runtime. |

No API key is configured by default. Binding to `127.0.0.1` prevents direct LAN access, but do not expose the port externally unless you intentionally add authentication and restrictive CORS settings.

## Troubleshooting

| Problem | Fix |
|---|---|
| "No runtime found" | `aipendrive runtime`, or put llamafile / llama-server in `server/`. |
| Model will not load | Run `aipendrive check <file>`; see `server.log` (desktop app) or the console. Very new architectures need a newer runtime. |
| Out of memory | Use the suggested settings: smaller `--ctx`, q4_0 cache, fewer `--gpu-layers`, or a smaller quantization. |
| "exceeds the available context size" | Raise `--ctx`. |
| Port in use | Stop the other server or pass `--port`. |
| GPU not used on Windows | Check the startup log for "offloaded N layers"; update the GPU driver. |
| Dashboard shows no GPU | Live GPU figures need `nvidia-smi` (NVIDIA only). |

## Project layout

```text
crates/core   detection, Hugging Face, GGUF, analysis, launch, status (+ tests)
crates/cli    aipendrive
crates/gui    aipendrive-gui (egui)
models/       your models (not in Git)
server/       the runtime (not in Git)
```

`cargo test` runs the checks. `.github/workflows/build.yml` builds and tests on Windows, macOS and Linux.

## Verdicts, templates and failures

**Chat models and helper files.** Files with `mtp`, `dflash`, `mmproj`, `draft` or `lora` in their place in a repository are helpers. They are listed separately, never rated, and cannot be started.

**Verdicts.** Every chat model gets a verdict with one or two sentences saying what decides it. "WILL FAIL AS SET - ONE-CLICK FIX" lists each setting to change, the old and new value, and why. "WILL NOT RUN" gives the memory needed, the memory available and the file size to look for. With GPU layers at 999, the app works out how many layers fit and uses that number.

**Templates.** Ten ready-made settings (safe first run, quick chat, balanced, writing, coding, long documents, huge context, faster prompts, low memory, CPU only), each checked against your model and computer.

```
aipendrive templates
aipendrive templates models/some-model.gguf
aipendrive run models/some-model.gguf --template coding
aipendrive explain server.log
```

All figures are estimates from file sizes and your hardware. A model design newer than your runtime can still fail to load; the app says when it is unsure.

## Releases

`.github/workflows/release.yml` publishes a release by itself. To make one, change `version` under `[workspace.package]` in `Cargo.toml`, commit and push to `main`. It tests and builds on all three systems, then creates the tag `vX.Y.Z` and attaches one zip per system that built (Windows x64, macOS Intel, which Apple Silicon Macs run through Rosetta, Linux x64) with checksums. Pushes that keep the same version release nothing. If one system fails, the others are still released. To add the missing one after a temporary failure, use **Re-run failed jobs** on that run; if the fix needs a code change, raise the version. If every build fails, no tag is created.

The binaries are not code-signed, so Windows SmartScreen and macOS Gatekeeper will warn on first launch.

## License

MIT — see `LICENSE`.
