// Pinned b12211 forward-only attention-head causal probe. No model writes.
#include "llama.h"
#include "ggml-backend.h"
#include <algorithm>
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
static void quiet(enum ggml_log_level level, const char * text, void *) {
    if (level >= GGML_LOG_LEVEL_WARN) std::fputs(text, stderr);
}
static bool callback(ggml_tensor * t, bool ask, void * opaque) {
    auto * p = static_cast<Probe *>(opaque);
    std::string name(t->name);
    bool wanted = name.rfind("kqv_out-", 0) == 0 || name == "result_norm";
    if (ask) return wanted;
    if (!wanted || t->type != GGML_TYPE_F32 || t->ne[2] != 1 ||
        t->ne[3] != 1 || t->nb[0] != 4) return true;
    if (name == "kqv_out-" + std::to_string(p->layer) && p->factor != 1.f) {
        for (int64_t pos = 0; pos < t->ne[1]; ++pos) {
            for (int ch : p->channels) {
                if (ch < 0 || ch >= t->ne[0]) return false;
                float v;
                size_t at = pos * t->nb[1] + ch * t->nb[0];
                ggml_backend_tensor_get(t, &v, at, sizeof(v));
                v *= p->factor;
                ggml_backend_tensor_set(t, &v, at, sizeof(v));
                ++p->changes;
            }
        }
    }
    std::vector<float> row(t->ne[0]);
    ggml_backend_tensor_get(t, row.data(), (t->ne[1]-1)*t->nb[1], row.size()*4);
    p->traces[name] = std::move(row);
    return true;
}
extern "C" {
void * astra_open(const char * path, const char * backend, int threads) {
    llama_log_set(quiet, nullptr); ggml_log_set(quiet, nullptr);
    ggml_backend_load_all_from_path(backend); llama_backend_init();
    auto * p = new Probe;
    auto mp = llama_model_default_params(); mp.n_gpu_layers = 0;
    p->model = llama_model_load_from_file(path, mp);
    if (!p->model) { delete p; return nullptr; }
    p->vocab = llama_model_get_vocab(p->model);
    auto cp = llama_context_default_params();
    cp.n_ctx=2048; cp.n_batch=128; cp.n_ubatch=64; cp.n_seq_max=1;
    cp.n_threads=threads; cp.n_threads_batch=threads;
    cp.cb_eval=callback; cp.cb_eval_user_data=p;
    cp.offload_kqv=false; cp.op_offload=false; cp.no_perf=true;
    p->ctx=llama_init_from_model(p->model, cp);
    if (!p->ctx) { llama_model_free(p->model); delete p; return nullptr; }
    return p;
}
void astra_close(void * ptr) {
    auto * p=static_cast<Probe *>(ptr); if (!p) return;
    llama_free(p->ctx); llama_model_free(p->model); delete p;
}
int astra_tokenize(void * ptr,const char * text,int32_t * ids,int cap,bool special) {
    return llama_tokenize(static_cast<Probe *>(ptr)->vocab,text,std::strlen(text),ids,cap,special,true);
}
int astra_piece(void * ptr,int token,char * out,int cap) {
    return llama_token_to_piece(static_cast<Probe *>(ptr)->vocab,token,out,cap,0,true);
}
int astra_vocab_size(void * ptr) { return llama_vocab_n_tokens(static_cast<Probe *>(ptr)->vocab); }
void astra_intervene(void * ptr,int layer,const int32_t * ids,int count,float factor) {
    auto * p=static_cast<Probe *>(ptr); p->layer=layer;
    p->channels.assign(ids,ids+count); p->factor=factor;
}
int astra_eval(void * ptr,const int32_t * ids,int count,float * logits,int cap) {
    auto * p=static_cast<Probe *>(ptr);
    if(count<=0 || count>1800 || cap<llama_vocab_n_tokens(p->vocab)) return -10;
    llama_memory_clear(llama_get_memory(p->ctx),false);
    p->traces.clear(); p->changes=0;
    for(int at=0;at<count;at+=128) {
        auto b=llama_batch_get_one(const_cast<int32_t *>(ids+at),std::min(128,count-at));
        int err=llama_decode(p->ctx,b); if(err) return err;
    }
    auto * result=llama_get_logits_ith(p->ctx,-1); if(!result) return -11;
    std::copy(result,result+llama_vocab_n_tokens(p->vocab),logits); return 0;
}
int astra_trace(void * ptr,const char * name,float * out,int cap) {
    auto * p=static_cast<Probe *>(ptr); auto it=p->traces.find(name);
    if(it==p->traces.end()) return -1;
    if(cap<static_cast<int>(it->second.size())) return -static_cast<int>(it->second.size());
    std::copy(it->second.begin(),it->second.end(),out); return it->second.size();
}
int astra_trace_names(void * ptr,char * out,int cap) {
    std::string names; for(auto & kv:static_cast<Probe *>(ptr)->traces) names+=kv.first+"\n";
    if(cap<=static_cast<int>(names.size())) return -static_cast<int>(names.size()+1);
    std::memcpy(out,names.c_str(),names.size()+1); return names.size();
}
int astra_changes(void * ptr) { return static_cast<Probe *>(ptr)->changes; }
}
