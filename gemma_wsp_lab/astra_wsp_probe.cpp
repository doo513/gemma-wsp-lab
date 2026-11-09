// Pinned llama.cpp b12211 C API forward-only activations and causal intervention.
// No gradient graph, optimizer, model write, or output-head modification.
#include "llama.h"
#include "ggml-backend.h"
#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <map>
#include <string>
#include <vector>

struct Probe {
    llama_model * model = nullptr;
    llama_context * ctx = nullptr;
    const llama_vocab * vocab = nullptr;
    std::map<std::string, std::vector<float>> traces;
    int layer = -1;
    std::vector<int> channels;
    float factor = 1.f;
    int changes = 0;
};

static void log_quiet(enum ggml_log_level level, const char * text, void *) {
    if (level >= GGML_LOG_LEVEL_WARN) std::fputs(text, stderr);
}

static bool callback(ggml_tensor * t, bool ask, void * opaque) {
    Probe * p = static_cast<Probe *>(opaque);
    std::string name(t->name);
    bool wanted = name.find("ffn_geglu-") == 0 || name.find("ffn_out-") == 0 ||
                  name.find("ffn_post_norm-") == 0 || name.find("l_out-") == 0 || name == "result_norm";
    if (ask) return wanted;
    if (!wanted || t->type != GGML_TYPE_F32 || t->ne[2] != 1 || t->ne[3] != 1 || t->nb[0] != 4) return true;
    if (name == "ffn_geglu-" + std::to_string(p->layer) && p->factor != 1.f) {
        // Applied to every token, not merely the final prediction token.
        // Algebraically equivalent to multiplying selected FFN-up weight rows.
        for (int64_t token = 0; token < t->ne[1]; ++token) {
            for (int channel : p->channels) {
                if (channel < 0 || channel >= t->ne[0]) return false;
                float value;
                size_t at = token * t->nb[1] + channel * t->nb[0];
                ggml_backend_tensor_get(t, &value, at, sizeof(value));
                value *= p->factor;
                ggml_backend_tensor_set(t, &value, at, sizeof(value));
                ++p->changes;
            }
        }
    }
    std::vector<float> row(t->ne[0]);
    ggml_backend_tensor_get(t, row.data(), (t->ne[1]-1) * t->nb[1], row.size() * sizeof(float));
    p->traces[name] = std::move(row);
    return true;
}

extern "C" {
void * astra_open(const char * model_path, const char * backend_dir, int threads) {
    llama_log_set(log_quiet, nullptr);
    ggml_log_set(log_quiet, nullptr);
    ggml_backend_load_all_from_path(backend_dir);
    llama_backend_init();
    Probe * p = new Probe;
    auto mp = llama_model_default_params();
    mp.n_gpu_layers = 0;
    p->model = llama_model_load_from_file(model_path, mp);
    if (!p->model) { delete p; return nullptr; }
    p->vocab = llama_model_get_vocab(p->model);
    auto cp = llama_context_default_params();
    cp.n_ctx = 2048; cp.n_batch = 128; cp.n_ubatch = 64; cp.n_seq_max = 1;
    cp.n_threads = threads; cp.n_threads_batch = threads;
    cp.cb_eval = callback; cp.cb_eval_user_data = p;
    cp.offload_kqv = false; cp.op_offload = false; cp.no_perf = true;
    p->ctx = llama_init_from_model(p->model, cp);
    if (!p->ctx) { llama_model_free(p->model); delete p; return nullptr; }
    return p;
}

void astra_close(void * ptr) {
    Probe * p = static_cast<Probe *>(ptr);
    if (!p) return;
    llama_free(p->ctx); llama_model_free(p->model); delete p;
}

int astra_tokenize(void * ptr, const char * text, int32_t * tokens, int cap, bool add_special) {
    Probe * p = static_cast<Probe *>(ptr);
    return llama_tokenize(p->vocab, text, std::strlen(text), tokens, cap, add_special, true);
}

int astra_piece(void * ptr, int token, char * out, int cap) {
    return llama_token_to_piece(static_cast<Probe *>(ptr)->vocab, token, out, cap, 0, true);
}

int astra_vocab_size(void * ptr) { return llama_vocab_n_tokens(static_cast<Probe *>(ptr)->vocab); }

void astra_intervene(void * ptr, int layer, const int32_t * channels, int count, float factor) {
    Probe * p = static_cast<Probe *>(ptr);
    p->layer = layer; p->channels.assign(channels, channels+count); p->factor = factor;
}

int astra_eval(void * ptr, const int32_t * tokens, int count, float * logits, int cap) {
    Probe * p = static_cast<Probe *>(ptr);
    if (count <= 0 || count > 1800 || cap < llama_vocab_n_tokens(p->vocab)) return -10;
    llama_memory_clear(llama_get_memory(p->ctx), false);
    p->traces.clear(); p->changes = 0;
    for (int start = 0; start < count; start += 128) {
        auto batch = llama_batch_get_one(const_cast<int32_t *>(tokens+start), std::min(128,count-start));
        int err = llama_decode(p->ctx, batch);
        if (err) return err;
    }
    float * result = llama_get_logits_ith(p->ctx, -1);
    if (!result) return -11;
    std::copy(result, result+llama_vocab_n_tokens(p->vocab), logits);
    return 0;
}

int astra_trace(void * ptr, const char * name, float * output, int cap) {
    Probe * p = static_cast<Probe *>(ptr);
    auto it = p->traces.find(name);
    if (it == p->traces.end()) return -1;
    if (cap < static_cast<int>(it->second.size())) return -static_cast<int>(it->second.size());
    std::copy(it->second.begin(), it->second.end(), output);
    return it->second.size();
}

int astra_trace_names(void * ptr, char * output, int cap) {
    std::string names;
    for (auto & kv : static_cast<Probe *>(ptr)->traces) names += kv.first + "\n";
    if (cap <= static_cast<int>(names.size())) return -static_cast<int>(names.size()+1);
    std::memcpy(output, names.c_str(), names.size()+1);
    return names.size();
}

int astra_changes(void * ptr) { return static_cast<Probe *>(ptr)->changes; }
}
