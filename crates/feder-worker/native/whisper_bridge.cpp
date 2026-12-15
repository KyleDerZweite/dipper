#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <exception>
#include <string>
#include <stdexcept>

#ifdef FEDER_HAS_WHISPER
#include "whisper.h"
#include "ggml-backend.h"
#endif

struct FederGpu {
    char backend[64];
    char name[128];
    char description[512];
    char pci_id[128];
    uint32_t gpu_index;
};

static void copy_text(char * target, size_t capacity, const char * source) {
    if (capacity) std::snprintf(target, capacity, "%s", source ? source : "");
}

#ifdef FEDER_HAS_WHISPER
struct FederContext {
    whisper_context * native = nullptr;
    bool gpu_failed = false;
    bool gpu_selected = false;
};

static void log_to_stderr(enum ggml_log_level, const char * text, void * opaque) {
    // The pinned loader can continue with CPU if GPU initialization fails.
    // Treat that path as failure rather than presenting it as the chosen baseline.
    auto * context = static_cast<FederContext *>(opaque);
    if (text && std::strstr(text, "whisper_backend_init_gpu: using ")) context->gpu_selected = true;
    if (text && (std::strstr(text, "whisper_backend_init_gpu: failed") ||
                 std::strstr(text, "whisper_backend_init_gpu: no GPU found"))) context->gpu_failed = true;
    if (text) std::fputs(text, stderr);
}
#endif

extern "C" void * feder_whisper_prepare(const char * model, const char * required_gpu,
                                          int expected_decoder_layers, int expected_ftype,
                                          FederGpu * gpu, char * error, size_t error_size) {
#ifdef FEDER_HAS_WHISPER
    if (expected_decoder_layers != 4 && expected_decoder_layers != 32) {
        copy_text(error, error_size, "unsupported Whisper model profile");
        return nullptr;
    }
    if (expected_ftype != GGML_FTYPE_MOSTLY_F16 &&
        expected_ftype != GGML_FTYPE_MOSTLY_Q8_0 &&
        expected_ftype != GGML_FTYPE_MOSTLY_Q5_0) {
        copy_text(error, error_size, "unsupported Whisper quantization profile");
        return nullptr;
    }
    if (expected_decoder_layers == 32 && expected_ftype != GGML_FTYPE_MOSTLY_F16) {
        copy_text(error, error_size, "large-v3 profile requires an F16 Whisper model");
        return nullptr;
    }
    auto * context = new FederContext();
    try {
        whisper_log_set(log_to_stderr, context);
        ggml_log_set(log_to_stderr, context);
        ggml_backend_load_all();
        const bool force_cpu = (required_gpu && std::strcmp(required_gpu, "cpu") == 0);
        const bool match_any = (!required_gpu || required_gpu[0] == '\0');
        int gpu_index = 0;
        int selected = -1;
        bool selected_is_discrete = false;
        if (!force_cpu) {
            for (size_t index = 0; index < ggml_backend_dev_count(); ++index) {
                auto * device = ggml_backend_dev_get(index);
                ggml_backend_dev_props properties;
                ggml_backend_dev_get_props(device, &properties);
                if (properties.type != GGML_BACKEND_DEVICE_TYPE_GPU &&
                    properties.type != GGML_BACKEND_DEVICE_TYPE_IGPU) continue;
                const char * backend = ggml_backend_reg_name(ggml_backend_dev_backend_reg(device));
                if (backend && std::strcmp(backend, "Vulkan") == 0 && properties.description) {
                    const bool is_discrete = (properties.type == GGML_BACKEND_DEVICE_TYPE_GPU);
                    if (match_any) {
                        if (selected < 0 || (is_discrete && !selected_is_discrete)) {
                            selected = gpu_index;
                            selected_is_discrete = is_discrete;
                            copy_text(gpu->backend, sizeof(gpu->backend), backend);
                            copy_text(gpu->name, sizeof(gpu->name), properties.name);
                            copy_text(gpu->description, sizeof(gpu->description), properties.description);
                            copy_text(gpu->pci_id, sizeof(gpu->pci_id), properties.device_id);
                            gpu->gpu_index = static_cast<uint32_t>(gpu_index);
                        }
                    } else if (std::strstr(properties.description, required_gpu)) {
                        if (selected >= 0) throw std::runtime_error("required GPU identity is ambiguous");
                        selected = gpu_index;
                        copy_text(gpu->backend, sizeof(gpu->backend), backend);
                        copy_text(gpu->name, sizeof(gpu->name), properties.name);
                        copy_text(gpu->description, sizeof(gpu->description), properties.description);
                        copy_text(gpu->pci_id, sizeof(gpu->pci_id), properties.device_id);
                        gpu->gpu_index = static_cast<uint32_t>(gpu_index);
                    }
                }
                ++gpu_index;
            }
        }
        auto set_cpu_identity = [&]() {
            copy_text(gpu->backend, sizeof(gpu->backend), "CPU");
            copy_text(gpu->name, sizeof(gpu->name), "CPU");
            copy_text(gpu->description, sizeof(gpu->description), "CPU (Fallback)");
            copy_text(gpu->pci_id, sizeof(gpu->pci_id), "");
            gpu->gpu_index = 0;
        };
        if (force_cpu || (match_any && selected < 0)) {
            set_cpu_identity();
            auto parameters = whisper_context_default_params();
            parameters.use_gpu = false;
            parameters.flash_attn = false;
            context->native = whisper_init_from_file_with_params(model, parameters);
            if (!context->native) throw std::runtime_error("Whisper CPU initialization failed");
        } else {
            if (selected < 0) throw std::runtime_error("required Vulkan GPU device is unavailable");
            auto parameters = whisper_context_default_params();
            parameters.use_gpu = true;
            parameters.gpu_device = selected;
            parameters.flash_attn = true;
            context->native = whisper_init_from_file_with_params(model, parameters);
            if (!context->native || !context->gpu_selected || context->gpu_failed) {
                if (match_any) {
                    if (context->native) {
                        whisper_free(context->native);
                        context->native = nullptr;
                    }
                    set_cpu_identity();
                    parameters.use_gpu = false;
                    parameters.flash_attn = false;
                    context->native = whisper_init_from_file_with_params(model, parameters);
                    if (!context->native) throw std::runtime_error("Whisper initialization failed (GPU and CPU fallback)");
                } else {
                    if (!context->native) throw std::runtime_error("Whisper initialization failed");
                    throw std::runtime_error("Vulkan initialization failed; CPU fallback rejected");
                }
            }
        }
        if (whisper_model_n_mels(context->native) != 128 ||
            whisper_model_n_audio_layer(context->native) != 32 ||
            whisper_model_n_text_layer(context->native) != expected_decoder_layers ||
            whisper_model_n_audio_state(context->native) != 1280 ||
            whisper_model_n_text_state(context->native) != 1280 ||
            whisper_model_ftype(context->native) != expected_ftype) {
            if (expected_decoder_layers == 32) {
                throw std::runtime_error("configured model does not match the float16 Whisper large-v3 profile");
            } else if (expected_ftype == GGML_FTYPE_MOSTLY_Q8_0) {
                throw std::runtime_error("configured model does not match the Q8_0 Whisper large-v3-turbo profile");
            } else if (expected_ftype == GGML_FTYPE_MOSTLY_Q5_0) {
                throw std::runtime_error("configured model does not match the Q5_0 Whisper large-v3-turbo profile");
            } else {
                throw std::runtime_error("configured model does not match the float16 Whisper large-v3-turbo profile");
            }
        }
        return context;
    } catch (const std::exception & exception) {
        copy_text(error, error_size, exception.what());
    } catch (...) { copy_text(error, error_size, "native preparation failed with unknown exception"); }
    if (context->native) whisper_free(context->native);
    whisper_log_set(nullptr, nullptr);
    ggml_log_set(nullptr, nullptr);
    delete context;
#else
    (void)model; (void)required_gpu; (void)expected_decoder_layers; (void)expected_ftype; (void)gpu;
    copy_text(error, error_size, "native runtime unavailable; build with FEDER_WHISPER_DIR at the pinned Vulkan checkout");
#endif
    return nullptr;
}

extern "C" int feder_whisper_recognize(void * opaque, const float * samples, int count,
                                        const char * language, int threads, int beam,
                                        char * text, size_t text_size, char * error, size_t error_size) {
#ifdef FEDER_HAS_WHISPER
    try {
        auto * context = static_cast<FederContext *>(opaque);
        auto parameters = whisper_full_default_params(
            beam <= 1 ? WHISPER_SAMPLING_GREEDY : WHISPER_SAMPLING_BEAM_SEARCH);
        parameters.language = language;
        // "auto" detects the spoken language and continues transcription. In the
        // pinned API, detect_language=true returns after detection without text.
        parameters.detect_language = false;
        parameters.translate = false;
        parameters.n_threads = threads;
        if (beam <= 1) {
            parameters.greedy.best_of = 1;
        } else {
            parameters.beam_search.beam_size = beam;
        }
        parameters.no_context = true;
        parameters.initial_prompt = nullptr;
        parameters.vad = false;
        parameters.print_special = false;
        parameters.print_progress = false;
        parameters.print_realtime = false;
        parameters.print_timestamps = false;
        int status = whisper_full(context->native, parameters, samples, count);
        if (status != 0) throw std::runtime_error("Whisper inference failed with code " + std::to_string(status));
        std::string transcript;
        for (int index = 0; index < whisper_full_n_segments(context->native); ++index) {
            const char * segment = whisper_full_get_segment_text(context->native, index);
            if (!segment) throw std::runtime_error("Whisper returned a null segment");
            size_t length = std::strlen(segment);
            if (length >= text_size || transcript.size() >= text_size - length)
                throw std::runtime_error("raw transcript exceeds configured limit");
            transcript.append(segment, length);
        }
        std::memcpy(text, transcript.c_str(), transcript.size() + 1);
        return 0;
    } catch (const std::exception & exception) { copy_text(error, error_size, exception.what()); }
    catch (...) { copy_text(error, error_size, "native inference failed with unknown exception"); }
#else
    (void)opaque; (void)samples; (void)count; (void)language; (void)threads; (void)beam; (void)text; (void)text_size;
    copy_text(error, error_size, "native runtime unavailable");
#endif
    return -1;
}

extern "C" void feder_whisper_free(void * opaque) {
#ifdef FEDER_HAS_WHISPER
    auto * context = static_cast<FederContext *>(opaque);
    if (context) {
        if (context->native) whisper_free(context->native);
        whisper_log_set(nullptr, nullptr);
        ggml_log_set(nullptr, nullptr);
        delete context;
    }
#else
    (void)opaque;
#endif
}

extern "C" size_t feder_whisper_list_devices(FederGpu * out, size_t max_count) {
    if (!out || max_count == 0) return 0;
    size_t written = 0;
#ifdef FEDER_HAS_WHISPER
    try {
        ggml_backend_load_all();
        // Discrete GPUs first, then integrated GPUs.
        for (int pass = 0; pass < 2; ++pass) {
            const auto wanted = (pass == 0) ? GGML_BACKEND_DEVICE_TYPE_GPU : GGML_BACKEND_DEVICE_TYPE_IGPU;
            uint32_t gpu_index = 0;
            for (size_t index = 0; index < ggml_backend_dev_count(); ++index) {
                auto * device = ggml_backend_dev_get(index);
                ggml_backend_dev_props properties;
                ggml_backend_dev_get_props(device, &properties);
                if (properties.type != GGML_BACKEND_DEVICE_TYPE_GPU &&
                    properties.type != GGML_BACKEND_DEVICE_TYPE_IGPU) continue;
                const char * backend = ggml_backend_reg_name(ggml_backend_dev_backend_reg(device));
                if (properties.type == wanted && backend && std::strcmp(backend, "Vulkan") == 0 &&
                    properties.description && written < max_count) {
                    copy_text(out[written].backend, sizeof(out[written].backend), backend);
                    copy_text(out[written].name, sizeof(out[written].name), properties.name);
                    copy_text(out[written].description, sizeof(out[written].description), properties.description);
                    copy_text(out[written].pci_id, sizeof(out[written].pci_id), properties.device_id);
                    out[written].gpu_index = gpu_index;
                    ++written;
                }
                ++gpu_index;
            }
        }
    } catch (...) {}
#endif
    if (written < max_count) {
        copy_text(out[written].backend, sizeof(out[written].backend), "CPU");
        copy_text(out[written].name, sizeof(out[written].name), "CPU");
        copy_text(out[written].description, sizeof(out[written].description), "CPU (Fallback)");
        copy_text(out[written].pci_id, sizeof(out[written].pci_id), "");
        out[written].gpu_index = 0;
        ++written;
    }
    return written;
}
