/*
 * la-tts — Logic Audio's own neural TTS runner.
 *
 * A small, dependency-free (at the source level) harness around ONNX Runtime.
 * It does not shell out to Piper or any other TTS binary: Logic Audio builds
 * the phoneme ids itself and runs the model graph directly.
 *
 * Supported graphs:
 *   vits    input(int64[1,N]) input_lengths(int64[1]) scales(float[3])
 *           -> float waveform [1,1,T]        (Piper / VITS voices)
 *   kokoro  input_ids(int64[1,N]) style(float[1,256]) speed(float[1])
 *           -> float waveform [1,T]          (Kokoro-82M)
 *
 * Build:
 *   cc -O2 -std=c11 -o la-tts la-tts.c \
 *      -I"$PREFIX/include/onnxruntime" -L"$PREFIX/lib" -lonnxruntime -lm
 *
 * Usage:
 *   la-tts --model M --kind vits|kokoro --ids ids.i32 --out out.wav \
 *          [--sample-rate 22050] [--length-scale 1] [--noise-scale .667]
 *          [--noise-w .8] [--style voice.bin] [--style-row -1] [--speed 1]
 *          [--threads N] [--lead-ms 80] [--tail-ms 100] [--inspect]
 */
#include <errno.h>
#include <math.h>
#include <stdarg.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#ifndef _WIN32
#include <dlfcn.h>
#endif

#include <onnxruntime_c_api.h>

static const OrtApi *ort = NULL;

static void die(const char *fmt, ...) {
  va_list ap;
  va_start(ap, fmt);
  fputs("la-tts: ", stderr);
  vfprintf(stderr, fmt, ap);
  fputc('\n', stderr);
  va_end(ap);
  exit(1);
}

#define ORT(expr)                                                              \
  do {                                                                         \
    OrtStatus *st__ = (expr);                                                  \
    if (st__) {                                                                \
      die("%s", ort->GetErrorMessage(st__));                                   \
      ort->ReleaseStatus(st__);                                                \
    }                                                                          \
  } while (0)

typedef struct {
  int64_t n;
  int32_t *v;
} Ids;

static Ids read_ids(const char *path) {
  FILE *f = fopen(path, "rb");
  if (!f) die("cannot open ids %s: %s", path, strerror(errno));
  if (fseek(f, 0, SEEK_END) != 0) die("cannot seek %s", path);
  long size = ftell(f);
  if (size <= 0 || size % 4 != 0) die("ids file %s is not int32 data", path);
  rewind(f);
  int32_t *v = malloc((size_t)size);
  if (!v) die("out of memory");
  if (fread(v, 1, (size_t)size, f) != (size_t)size) die("cannot read ids %s", path);
  fclose(f);
  return (Ids){.n = size / 4, .v = v};
}

static float *read_floats(const char *path, size_t *count) {
  FILE *f = fopen(path, "rb");
  if (!f) die("cannot open %s: %s", path, strerror(errno));
  if (fseek(f, 0, SEEK_END) != 0) die("cannot seek %s", path);
  long size = ftell(f);
  if (size <= 0 || size % 4 != 0) die("%s is not float32 data", path);
  rewind(f);
  float *v = malloc((size_t)size);
  if (!v) die("out of memory");
  if (fread(v, 1, (size_t)size, f) != (size_t)size) die("cannot read %s", path);
  fclose(f);
  *count = (size_t)size / 4;
  return v;
}

static void write_wav(const char *path, const float *samples, int64_t n,
                      int rate, int lead_ms, int tail_ms) {
  int64_t lead = (int64_t)rate * lead_ms / 1000;
  int64_t tail = (int64_t)rate * tail_ms / 1000;
  int64_t total = n + lead + tail;
  uint32_t data_bytes = (uint32_t)(total * 2);
  uint32_t riff_bytes = 36 + data_bytes;
  FILE *f = fopen(path, "wb");
  if (!f) die("cannot write %s: %s", path, strerror(errno));

  uint8_t h[44] = {0};
  memcpy(h + 0, "RIFF", 4);
  memcpy(h + 4, &riff_bytes, 4);
  memcpy(h + 8, "WAVEfmt ", 8);
  uint32_t fmt_len = 16, pcm = 1, channels = 1, byte_rate = (uint32_t)rate * 2;
  uint16_t block_align = 2, bits = 16;
  memcpy(h + 16, &fmt_len, 4);
  memcpy(h + 20, &pcm, 2);
  memcpy(h + 22, &channels, 2);
  memcpy(h + 24, &rate, 4);
  memcpy(h + 28, &byte_rate, 4);
  memcpy(h + 32, &block_align, 2);
  memcpy(h + 34, &bits, 2);
  memcpy(h + 36, "data", 4);
  memcpy(h + 40, &data_bytes, 4);
  if (fwrite(h, 1, 44, f) != 44) die("cannot write %s", path);

  int16_t zero = 0;
  for (int64_t i = 0; i < lead; i++) fwrite(&zero, 2, 1, f);
  for (int64_t i = 0; i < n; i++) {
    float s = samples[i];
    if (!isfinite(s)) s = 0;
    if (s > 1.0f) s = 1.0f;
    if (s < -1.0f) s = -1.0f;
    int16_t p = (int16_t)lrintf(s * 32767.0f);
    fwrite(&p, 2, 1, f);
  }
  for (int64_t i = 0; i < tail; i++) fwrite(&zero, 2, 1, f);
  fclose(f);
}

static int parse_int(const char *s, int def) {
  if (!s) return def;
  char *end = NULL;
  long v = strtol(s, &end, 10);
  return (end && *end == 0) ? (int)v : def;
}

static double parse_double(const char *s, double def) {
  if (!s) return def;
  char *end = NULL;
  double v = strtod(s, &end);
  return (end && *end == 0) ? v : def;
}

int main(int argc, char **argv) {
  const char *model = NULL, *kind = "vits", *ids_path = NULL, *out = NULL,
             *style_path = NULL, *device = "cpu";
  int rate = 22050, threads = 2, style_row = -1, inspect = 0, low_memory = 0, debug = 0, device_id = 0;
  int lead_ms = 80, tail_ms = 100;
  double length_scale = 1.0, noise_scale = 0.667, noise_w = 0.8, speed = 1.0;

  for (int i = 1; i < argc; i++) {
    const char *a = argv[i];
    const char *v = i + 1 < argc ? argv[i + 1] : NULL;
    if (!strcmp(a, "--model")) model = v, i++;
    else if (!strcmp(a, "--kind")) kind = v, i++;
    else if (!strcmp(a, "--ids")) ids_path = v, i++;
    else if (!strcmp(a, "--out")) out = v, i++;
    else if (!strcmp(a, "--style")) style_path = v, i++;
    else if (!strcmp(a, "--style-row")) style_row = parse_int(v, -1), i++;
    else if (!strcmp(a, "--sample-rate")) rate = parse_int(v, 22050), i++;
    else if (!strcmp(a, "--threads")) threads = parse_int(v, 2), i++;
    else if (!strcmp(a, "--length-scale")) length_scale = parse_double(v, 1.0), i++;
    else if (!strcmp(a, "--noise-scale")) noise_scale = parse_double(v, 0.667), i++;
    else if (!strcmp(a, "--noise-w")) noise_w = parse_double(v, 0.8), i++;
    else if (!strcmp(a, "--speed")) speed = parse_double(v, 1.0), i++;
    else if (!strcmp(a, "--lead-ms")) lead_ms = parse_int(v, 80), i++;
    else if (!strcmp(a, "--tail-ms")) tail_ms = parse_int(v, 100), i++;
    else if (!strcmp(a, "--inspect")) inspect = 1;
    else if (!strcmp(a, "--low-memory")) low_memory = 1;
    else if (!strcmp(a, "--device")) device = v, i++;
    else if (!strcmp(a, "--device-id")) device_id = parse_int(v, 0), i++;
    else if (!strcmp(a, "--debug")) debug = 1;
    else die("unknown option %s", a);
  }
  if (!model) die("--model is required");
  const char *api = OrtGetApiBase()->GetVersionString();
  ort = OrtGetApiBase()->GetApi(ORT_API_VERSION);
  if (!ort) die("ONNX Runtime C API %d is not available (runtime %s)", ORT_API_VERSION, api);

  OrtEnv *env = NULL;
  OrtSessionOptions *so = NULL;
  OrtSession *session = NULL;
  OrtAllocator *alloc = NULL;
  ORT(ort->CreateEnv(ORT_LOGGING_LEVEL_WARNING, "logic-audio", &env));
  ORT(ort->CreateSessionOptions(&so));
  ORT(ort->SetIntraOpNumThreads(so, threads));
  ORT(ort->SetSessionGraphOptimizationLevel(so, ORT_ENABLE_ALL));
  if (low_memory) {
    // Big fp16 graphs and a phone do not always agree. Turn off ORT's arena
    // and memory pattern so a small chunk can still run without a SIGKILL.
    ORT(ort->DisableCpuMemArena(so));
    ORT(ort->DisableMemPattern(so));
    ORT(ort->SetInterOpNumThreads(so, 1));
  }
  if (!strcmp(device, "gpu") || !strcmp(device, "cuda") || !strcmp(device, "rocm")) {
#ifndef _WIN32
    // The core ONNX Runtime library is CPU-only; an installed GPU build ships
    // its provider as a separate shared object. Load it explicitly so we can
    // fail with a useful message instead of silently running on the CPU.
    const char *libs[] = {
      "libonnxruntime_providers_cuda.so",
      "libonnxruntime_providers_cuda.dylib",
      "libonnxruntime_providers_rocm.so",
      "libonnxruntime_providers_rocm.dylib",
      NULL
    };
    const char *symbols[] = {
      "OrtSessionOptionsAppendExecutionProvider_CUDA",
      "OrtSessionOptionsAppendExecutionProvider_CUDA",
      "OrtSessionOptionsAppendExecutionProvider_ROCM",
      "OrtSessionOptionsAppendExecutionProvider_ROCM",
      NULL
    };
    void *handle = NULL;
    void *sym = NULL;
    for (int i = 0; libs[i] && !sym; i++) {
      handle = dlopen(libs[i], RTLD_NOW | RTLD_GLOBAL);
      if (handle) sym = dlsym(handle, symbols[i]);
    }
    if (!handle || !sym) {
      die("GPU device requested but no ONNX Runtime GPU provider could be loaded "
          "(set LD_LIBRARY_PATH or install a CUDA/ROCm build)");
    }
    typedef OrtStatus *(*AppendProviderFn)(OrtSessionOptions *, int);
    AppendProviderFn append = (AppendProviderFn)sym;
    OrtStatus *st = append(so, device_id);
    if (st) {
      const char *msg = ort->GetErrorMessage(st);
      die("could not enable the GPU provider: %s", msg ? msg : "unknown error");
    }
#else
    die("GPU device is not supported on this build");
#endif
  }
  ORT(ort->CreateSession(env, model, so, &session));
  if (debug) fprintf(stderr, "la-tts: model=%s kind=%s threads=%d low_memory=%d device=%s\n", model, kind, threads, low_memory, device);

  if (inspect) {
    ORT(ort->GetAllocatorWithDefaultOptions(&alloc));
    size_t n_in = 0, n_out = 0;
    ORT(ort->SessionGetInputCount(session, &n_in));
    ORT(ort->SessionGetOutputCount(session, &n_out));
    for (size_t i = 0; i < n_in; i++) {
      char *name = NULL;
      ORT(ort->SessionGetInputName(session, i, alloc, &name));
      OrtTypeInfo *ti = NULL;
      ORT(ort->SessionGetInputTypeInfo(session, i, &ti));
      const OrtTensorTypeAndShapeInfo *ts = NULL;
      ORT(ort->CastTypeInfoToTensorInfo(ti, &ts));
      size_t dims = 0;
      ONNXTensorElementDataType type;
      ORT(ort->GetTensorElementType(ts, &type));
      ORT(ort->GetDimensionsCount(ts, &dims));
      printf("input %s type=%d dims=", name, (int)type);
      for (size_t d = 0; d < dims; d++) {
        int64_t dim = 0;
        ORT(ort->GetDimensions(ts, &dim, 1));
        printf("%lld%s", (long long)dim, d + 1 < dims ? "," : "");
      }
      printf("\n");
      ort->ReleaseTypeInfo(ti);
      alloc->Free(alloc, name);
    }
    for (size_t i = 0; i < n_out; i++) {
      char *name = NULL;
      ORT(ort->SessionGetOutputName(session, i, alloc, &name));
      printf("output %s\n", name);
      alloc->Free(alloc, name);
    }
    return 0;
  }

  if (!ids_path) die("--ids is required");
  if (!out) die("--out is required");
  Ids ids = read_ids(ids_path);
  if (ids.n < 1) die("empty ids");
  int64_t *input = malloc((size_t)ids.n * sizeof(int64_t));
  if (!input) die("out of memory");
  for (int64_t i = 0; i < ids.n; i++) input[i] = ids.v[i];

  ORT(ort->GetAllocatorWithDefaultOptions(&alloc));
  OrtMemoryInfo *mem = NULL;
  ORT(ort->CreateCpuMemoryInfo(OrtArenaAllocator, OrtMemTypeDefault, &mem));

  const char *names[3];
  OrtValue *values[3];
  int n_inputs = 0;
  int64_t ids_shape[2] = {1, ids.n};

  if (!strcmp(kind, "vits")) {
    names[n_inputs] = "input";
    ORT(ort->CreateTensorWithDataAsOrtValue(mem, input,
                                            (size_t)ids.n * sizeof(int64_t),
                                            ids_shape, 2,
                                            ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
                                            &values[n_inputs]));
    n_inputs++;
    int64_t len = ids.n;
    int64_t len_shape[1] = {1};
    names[n_inputs] = "input_lengths";
    ORT(ort->CreateTensorWithDataAsOrtValue(mem, &len, sizeof(len), len_shape, 1,
                                            ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
                                            &values[n_inputs]));
    n_inputs++;
    float *scales = malloc(3 * sizeof(float));
    scales[0] = (float)noise_scale;
    scales[1] = (float)length_scale;
    scales[2] = (float)noise_w;
    int64_t scales_shape[1] = {3};
    names[n_inputs] = "scales";
    ORT(ort->CreateTensorWithDataAsOrtValue(mem, scales, 3 * sizeof(float),
                                            scales_shape, 1,
                                            ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                                            &values[n_inputs]));
    n_inputs++;
  } else if (!strcmp(kind, "kokoro")) {
    names[n_inputs] = "input_ids";
    ORT(ort->CreateTensorWithDataAsOrtValue(mem, input,
                                            (size_t)ids.n * sizeof(int64_t),
                                            ids_shape, 2,
                                            ONNX_TENSOR_ELEMENT_DATA_TYPE_INT64,
                                            &values[n_inputs]));
    n_inputs++;
    if (!style_path) die("kokoro requires --style");
    size_t style_count = 0;
    float *style = read_floats(style_path, &style_count);
    long rows = (long)(style_count / 256);
    if (rows < 1) die("style file is too small");
    // The Node side wraps the phoneme ids with boundary zeros. The style
    // vector is indexed by the phoneme count *before* those boundaries, so
    // subtract them rather than reading two rows too far into the voice.
    if (style_row < 0) {
      long tokens = (long)ids.n - 2;
      if (tokens < 0) tokens = 0;
      style_row = tokens < rows ? tokens : (long)rows - 1;
    }
    if (style_row >= rows) style_row = (long)rows - 1;
    float *row = style + (size_t)style_row * 256;
    int64_t style_shape[2] = {1, 256};
    names[n_inputs] = "style";
    ORT(ort->CreateTensorWithDataAsOrtValue(mem, row, 256 * sizeof(float),
                                            style_shape, 2,
                                            ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                                            &values[n_inputs]));
    n_inputs++;
    float *sp = malloc(sizeof(float));
    *sp = (float)speed;
    int64_t speed_shape[1] = {1};
    names[n_inputs] = "speed";
    ORT(ort->CreateTensorWithDataAsOrtValue(mem, sp, sizeof(float), speed_shape,
                                            1, ONNX_TENSOR_ELEMENT_DATA_TYPE_FLOAT,
                                            &values[n_inputs]));
    n_inputs++;
  } else {
    die("unknown kind %s (use vits or kokoro)", kind);
  }

  char *out_name = NULL;
  ORT(ort->SessionGetOutputName(session, 0, alloc, &out_name));
  OrtValue *output = NULL;
  ORT(ort->Run(session, NULL, names, (const OrtValue *const *)values, n_inputs,
               (const char *const *)&out_name, 1, &output));

  OrtTensorTypeAndShapeInfo *info = NULL;
  ORT(ort->GetTensorTypeAndShape(output, &info));
  size_t count = 0;
  ORT(ort->GetTensorShapeElementCount(info, &count));
  float *samples = NULL;
  ORT(ort->GetTensorMutableData(output, (void **)&samples));
  if (count == 0) die("model returned no samples");
  if (debug) {
    double sum = 0.0, peak = 0.0;
    size_t bad = 0;
    for (size_t i = 0; i < count; i++) {
      float s = samples[i];
      if (!isfinite(s)) { bad++; continue; }
      double a = fabs((double)s);
      if (a > peak) peak = a;
      sum += (double)s * (double)s;
    }
    fprintf(stderr, "la-tts: samples=%zu peak=%.4f rms=%.4f nonfinite=%zu\n",
            count, peak, sqrt(sum / (double)count), bad);
  }

  write_wav(out, samples, (int64_t)count, rate, lead_ms, tail_ms);
  fprintf(stderr, "la-tts: wrote %s (%lld samples, %.2fs)\n", out,
          (long long)count, (double)count / (double)rate);
  return 0;
}
