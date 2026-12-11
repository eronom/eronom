#include "App.h"
#include <cstdio>
#include <string>
#include <vector>
#include <functional>
#include <cstring>
#include <cstdint>
#include <atomic>

// ─── Cranelift Native AOT HTTP Engine ───────────────────────────────────────

constexpr uint32_t ER_CLIF_MAGIC_REQ = 0x45525251; // 'ERRQ'
constexpr uint32_t ER_CLIF_MAGIC_OBJ = 0x45524F42; // 'EROB'

struct ErClifResponseToken {
    std::atomic<uWS::HttpResponse<false>*> res;
    std::atomic<bool> aborted{false};
    std::atomic<bool> responded{false};
    std::atomic<uint32_t> ref_count{2}; // 1 for uWS onAborted wrapper, 1 for active callback

    ErClifResponseToken(uWS::HttpResponse<false>* r) : res(r) {}

    void add_ref() {
        ref_count.fetch_add(1, std::memory_order_relaxed);
    }

    void release() {
        if (ref_count.fetch_sub(1, std::memory_order_acq_rel) == 1) {
            delete this;
        }
    }
};

struct ErClifAbortHandler {
    ErClifResponseToken* token;
    explicit ErClifAbortHandler(ErClifResponseToken* t) : token(t) {}
    ErClifAbortHandler(const ErClifAbortHandler& o) : token(o.token) {
        if (token) token->add_ref();
    }
    ErClifAbortHandler(ErClifAbortHandler&& o) noexcept : token(o.token) {
        o.token = nullptr;
    }
    ErClifAbortHandler& operator=(const ErClifAbortHandler& o) {
        if (this != &o) {
            if (token) token->release();
            token = o.token;
            if (token) token->add_ref();
        }
        return *this;
    }
    ErClifAbortHandler& operator=(ErClifAbortHandler&& o) noexcept {
        if (this != &o) {
            if (token) token->release();
            token = o.token;
            o.token = nullptr;
        }
        return *this;
    }
    ~ErClifAbortHandler() {
        if (token) token->release();
    }
    void operator()() {
        if (token) {
            token->aborted.store(true, std::memory_order_release);
            token->res.store(nullptr, std::memory_order_release);
        }
    }
};

struct ErClifReq {
    uint32_t magic;
    std::string path;
    std::string method;
    std::string url;
    std::string body;
    ErClifResponseToken* token;
};

extern "C" {

const char* er_clif_req_get_path(void* req_ptr) {
    if (!req_ptr) return "";
    return static_cast<ErClifReq*>(req_ptr)->path.c_str();
}

const char* er_clif_req_get_method(void* req_ptr) {
    if (!req_ptr) return "";
    return static_cast<ErClifReq*>(req_ptr)->method.c_str();
}

const char* er_clif_req_get_url(void* req_ptr) {
    if (!req_ptr) return "";
    return static_cast<ErClifReq*>(req_ptr)->url.c_str();
}

const char* er_clif_req_get_body(void* req_ptr) {
    if (!req_ptr) return "";
    return static_cast<ErClifReq*>(req_ptr)->body.c_str();
}

struct ErClifProp {
    char key[64];
    int64_t value;
};

struct ErClifObject {
    uint32_t magic;
    uint32_t count;
    uint32_t cap;
    ErClifProp props[64];
};

const char* er_clif_as_str(int64_t val) {
    if (!val) return "";
    uint64_t u = static_cast<uint64_t>(val);
    if ((u & 0xffff000000000000ULL) == 0xfff4000000000000ULL) {
        return reinterpret_cast<const char*>(u & 0x0000ffffffffffffULL);
    }
    if ((u & 0xffff000000000000ULL) == 0 && u >= 0x1000) {
        auto* magic_ptr = reinterpret_cast<const uint32_t*>(u);
        if (*magic_ptr == ER_CLIF_MAGIC_OBJ || *magic_ptr == ER_CLIF_MAGIC_REQ) {
            return "";
        }
        return reinterpret_cast<const char*>(u);
    }
    return "";
}

int64_t er_clif_alloc_object() {
    auto* obj = new ErClifObject();
    obj->magic = ER_CLIF_MAGIC_OBJ;
    obj->count = 0;
    obj->cap = 64;
    return reinterpret_cast<int64_t>(obj);
}

void er_clif_object_set(int64_t obj_val, int64_t key_val, int64_t val) {
    auto* obj = reinterpret_cast<ErClifObject*>(obj_val);
    if (!obj || obj->magic != ER_CLIF_MAGIC_OBJ) return;
    const char* key = er_clif_as_str(key_val);
    if (!key) return;
    for (uint32_t i = 0; i < obj->count; ++i) {
        if (std::strcmp(obj->props[i].key, key) == 0) {
            obj->props[i].value = val;
            return;
        }
    }
    if (obj->count < obj->cap) {
        std::strncpy(obj->props[obj->count].key, key, 63);
        obj->props[obj->count].key[63] = '\0';
        obj->props[obj->count].value = val;
        obj->count++;
    }
}

int64_t er_clif_object_get(int64_t obj_val, int64_t key_val) {
    auto* obj = reinterpret_cast<ErClifObject*>(obj_val);
    const char* key = er_clif_as_str(key_val);
    if (!obj || !key) return 0;
    if (obj->magic == ER_CLIF_MAGIC_REQ) {
        auto* req = reinterpret_cast<ErClifReq*>(obj_val);
        if (std::strcmp(key, "path") == 0) {
            return reinterpret_cast<int64_t>(req->path.c_str());
        }
        if (std::strcmp(key, "method") == 0) {
            return reinterpret_cast<int64_t>(req->method.c_str());
        }
        if (std::strcmp(key, "url") == 0) {
            return reinterpret_cast<int64_t>(req->url.c_str());
        }
        if (std::strcmp(key, "body") == 0) {
            return reinterpret_cast<int64_t>(req->body.c_str());
        }
        return 0;
    }
    if (obj->magic != ER_CLIF_MAGIC_OBJ) return 0;
    for (uint32_t i = 0; i < obj->count; ++i) {
        if (std::strcmp(obj->props[i].key, key) == 0) {
            return obj->props[i].value;
        }
    }
    return 0;
}

int64_t er_clif_object_get_str(int64_t obj_val, const char* key) {
    auto* obj = reinterpret_cast<ErClifObject*>(obj_val);
    if (!obj || !key) return 0;
    if (obj->magic == ER_CLIF_MAGIC_REQ) {
        auto* req = reinterpret_cast<ErClifReq*>(obj_val);
        if (std::strcmp(key, "path") == 0) {
            return reinterpret_cast<int64_t>(req->path.c_str());
        }
        if (std::strcmp(key, "method") == 0) {
            return reinterpret_cast<int64_t>(req->method.c_str());
        }
        if (std::strcmp(key, "url") == 0) {
            return reinterpret_cast<int64_t>(req->url.c_str());
        }
        if (std::strcmp(key, "body") == 0) {
            return reinterpret_cast<int64_t>(req->body.c_str());
        }
        return 0;
    }
    if (obj->magic != ER_CLIF_MAGIC_OBJ) return 0;
    for (uint32_t i = 0; i < obj->count; ++i) {
        if (std::strcmp(obj->props[i].key, key) == 0) {
            return obj->props[i].value;
        }
    }
    return 0;
}

int64_t er_clif_str_eq(int64_t a, int64_t b) {
    if (a == b) return 1;
    const char* sa = er_clif_as_str(a);
    const char* sb = er_clif_as_str(b);
    if (sa && sb && std::strcmp(sa, sb) == 0) return 1;
    return 0;
}

void er_clif_json_serialize_value(int64_t val, std::string& out) {
    if (!val) {
        out += "null";
        return;
    }
    uint64_t u = static_cast<uint64_t>(val);

    if ((u & 0xffff000000000000ULL) == 0 && u >= 0x1000) {
        auto* magic_ptr = reinterpret_cast<const uint32_t*>(u);
        if (*magic_ptr == ER_CLIF_MAGIC_OBJ) {
            auto* obj = reinterpret_cast<ErClifObject*>(val);
            out += '{';
            for (uint32_t i = 0; i < obj->count; ++i) {
                if (i > 0) out += ',';
                out += '"';
                out += obj->props[i].key;
                out += "\":";
                er_clif_json_serialize_value(obj->props[i].value, out);
            }
            out += '}';
            return;
        }
        if (*magic_ptr == ER_CLIF_MAGIC_REQ) {
            auto* req = reinterpret_cast<ErClifReq*>(val);
            out += "{\"path\":\"";
            out += req->path;
            out += "\",\"method\":\"";
            out += req->method;
            out += "\"}";
            return;
        }
    }

    if ((u & 0xffff000000000000ULL) == 0xfff4000000000000ULL) {
        const char* s = reinterpret_cast<const char*>(u & 0x0000ffffffffffffULL);
        out += '"';
        if (s) {
            for (const char* p = s; *p; ++p) {
                if (*p == '"') out += "\\\"";
                else if (*p == '\\') out += "\\\\";
                else if (*p == '\n') out += "\\n";
                else if (*p == '\r') out += "\\r";
                else if (*p == '\t') out += "\\t";
                else out += *p;
            }
        }
        out += '"';
        return;
    }

    const char* s = er_clif_as_str(val);
    if (s && *s) {
        out += '"';
        for (const char* p = s; *p; ++p) {
            if (*p == '"') out += "\\\"";
            else if (*p == '\\') out += "\\\\";
            else if (*p == '\n') out += "\\n";
            else if (*p == '\r') out += "\\r";
            else if (*p == '\t') out += "\\t";
            else out += *p;
        }
        out += '"';
        return;
    }

    if ((val & 0xffff000000000000ULL) == 0) {
        out += std::to_string(val);
        return;
    }
    out += "null";
}

int64_t er_clif_json_stringify(int64_t val) {
    std::string buf;
    er_clif_json_serialize_value(val, buf);
    char* res = new char[buf.size() + 1];
    std::memcpy(res, buf.c_str(), buf.size() + 1);
    return reinterpret_cast<int64_t>(res);
}

int64_t er_clif_str_concat(int64_t a, int64_t b) {
    const char* sa = er_clif_as_str(a);
    const char* sb = er_clif_as_str(b);
    size_t la = sa ? std::strlen(sa) : 0;
    size_t lb = sb ? std::strlen(sb) : 0;
    char* res = new char[la + lb + 1];
    if (la > 0) std::memcpy(res, sa, la);
    if (lb > 0) std::memcpy(res + la, sb, lb);
    res[la + lb] = '\0';
    return reinterpret_cast<int64_t>(res);
}

typedef int64_t (*ErClifFetchCallback)(void* req_ptr);

static ErClifResponseToken* g_clif_token = nullptr;

static std::string er_clif_status_line(int32_t status) {
    switch (status) {
        case 200: return "200 OK";
        case 201: return "201 Created";
        case 204: return "204 No Content";
        case 301: return "301 Moved Permanently";
        case 302: return "302 Found";
        case 400: return "400 Bad Request";
        case 404: return "404 Not Found";
        case 500: return "500 Internal Server Error";
        default: return std::to_string(status) + " OK";
    }
}

static bool er_clif_is_content_length_key(std::string_view k) {
    constexpr std::string_view target = "content-length";
    if (k.size() != target.size()) return false;
    for (size_t i = 0; i < target.size(); ++i) {
        char ch = k[i];
        if (ch >= 'A' && ch <= 'Z') ch = static_cast<char>(ch + ('a' - 'A'));
        if (ch != target[i]) return false;
    }
    return true;
}

void er_clif_respond(int32_t status, const char* content_type, const char* body, size_t body_len) {
    if (!g_clif_token) return;
    auto* token = g_clif_token;
    if (token->aborted.load(std::memory_order_acquire)) return;
    bool expected = false;
    if (!token->responded.compare_exchange_strong(expected, true, std::memory_order_acq_rel)) {
        return;
    }
    auto* res = token->res.load(std::memory_order_acquire);
    if (!res) return;

    std::string status_str = er_clif_status_line(status);

    res->writeStatus(status_str);
    if (content_type && std::strlen(content_type) > 0) {
        res->writeHeader("content-type", content_type);
    }
    res->end(std::string_view(body ? body : "", body_len));
}

void er_clif_serve(int32_t port, ErClifFetchCallback fetch_fn) {
    if (port <= 0) port = 3000;
    auto app = uWS::App();
    app.any("/*", [fetch_fn](auto* res, auto* req) {
        auto* token = new ErClifResponseToken(res);
        res->onAborted(ErClifAbortHandler(token));

        ErClifReq clif_req;
        clif_req.magic = ER_CLIF_MAGIC_REQ;
        clif_req.path = std::string(req->getUrl());
        clif_req.method = std::string(req->getCaseSensitiveMethod());
        clif_req.url = std::string(req->getFullUrl());
        clif_req.token = token;

        g_clif_token = token;
        int64_t ret = fetch_fn ? fetch_fn(&clif_req) : 0;

        if (!token->aborted.load(std::memory_order_acquire) && !token->responded.load(std::memory_order_acquire)) {
            if (ret != 0) {
                int64_t is_resp = er_clif_object_get_str(ret, "_isResponse");
                if (is_resp) {
                    int64_t status = er_clif_object_get_str(ret, "status");
                    if (status <= 0) status = 200;
                    int64_t body_val = er_clif_object_get_str(ret, "body");
                    const char* body_str = er_clif_as_str(body_val);
                    int64_t headers_val = er_clif_object_get_str(ret, "headers");
                    const char* content_type = "text/plain; charset=utf-8";
                    if (headers_val) {
                        int64_t ct_val = er_clif_object_get_str(headers_val, "content-type");
                        const char* ct_str = er_clif_as_str(ct_val);
                        if (ct_str && std::strlen(ct_str) > 0) content_type = ct_str;
                    }
                    er_clif_respond((int32_t)status, content_type, body_str, body_str ? std::strlen(body_str) : 0);
                } else {
                    std::string json_body;
                    er_clif_json_serialize_value(ret, json_body);
                    er_clif_respond(200, "application/json; charset=utf-8", json_body.c_str(), json_body.size());
                }
            } else {
                er_clif_respond(200, "text/plain; charset=utf-8", "OK", 2);
            }
        }
        g_clif_token = nullptr;
    });

    app.listen(port, [port](auto* listen_socket) {
        if (listen_socket) {
            std::printf("[HTTP] Server listening on http://localhost:%d\n", port);
            std::fflush(stdout);
        } else {
            std::fprintf(stderr, "[HTTP] Failed to listen on port %d\n", port);
        }
    });

    app.run();
}

void er_clif_serve_config(int64_t config_val) {
    int32_t port = 3000;
    int64_t port_val = er_clif_object_get_str(config_val, "port");
    if (port_val > 0 && port_val <= 65535) {
        port = static_cast<int32_t>(port_val);
    }
    int64_t fetch_fn_val = er_clif_object_get_str(config_val, "fetch");
    ErClifFetchCallback fetch_fn = reinterpret_cast<ErClifFetchCallback>(fetch_fn_val);
    er_clif_serve(port, fetch_fn);
}

bool er_clif_aot_begin_stream(
    void* token_ptr,
    int32_t status,
    const char* const* header_keys,
    const size_t* header_key_lens,
    const char* const* header_vals,
    const size_t* header_val_lens,
    size_t header_count
) {
    if (!token_ptr) return false;
    auto* token = static_cast<ErClifResponseToken*>(token_ptr);
    if (token->aborted.load(std::memory_order_acquire)) return false;
    bool expected = false;
    if (!token->responded.compare_exchange_strong(expected, true, std::memory_order_acq_rel)) {
        return false;
    }
    auto* res = token->res.load(std::memory_order_acquire);
    if (!res) return false;

    res->writeStatus(er_clif_status_line(status));
    if (header_keys && header_key_lens && header_vals && header_val_lens) {
        for (size_t i = 0; i < header_count; ++i) {
            if (!header_keys[i] || !header_vals[i]) continue;
            std::string_view k(header_keys[i], header_key_lens[i]);
            if (er_clif_is_content_length_key(k)) continue;
            res->writeHeader(k, std::string_view(header_vals[i], header_val_lens[i]));
        }
    }
    return true;
}

bool er_clif_aot_write_chunk(void* token_ptr, const char* data, size_t data_len) {
    if (!token_ptr) return false;
    auto* token = static_cast<ErClifResponseToken*>(token_ptr);
    if (token->aborted.load(std::memory_order_acquire)) return false;
    if (data_len == 0) return true;
    auto* res = token->res.load(std::memory_order_acquire);
    if (!res) return false;
    return res->write(std::string_view(data ? data : "", data_len));
}

bool er_clif_aot_end_stream(void* token_ptr, const char* data, size_t data_len) {
    if (!token_ptr) return false;
    auto* token = static_cast<ErClifResponseToken*>(token_ptr);
    if (token->aborted.load(std::memory_order_acquire)) return false;
    auto* res = token->res.load(std::memory_order_acquire);
    if (!res) return false;
    token->responded.store(true, std::memory_order_release);
    res->end(std::string_view(data ? data : "", data ? data_len : 0));
    return true;
}

typedef void (*ErAotHttpHandler)(
    void* user_data,
    void* res_token,
    const char* method_ptr, size_t method_len,
    const char* path_ptr, size_t path_len,
    const char* url_ptr, size_t url_len,
    const char* query_ptr, size_t query_len,
    const char* headers_ptr, size_t headers_len,
    const char* body_ptr, size_t body_len
);

void er_clif_aot_write_response(
    void* token_ptr,
    int32_t status,
    const char* const* header_keys,
    const size_t* header_key_lens,
    const char* const* header_vals,
    const size_t* header_val_lens,
    size_t header_count,
    const char* body,
    size_t body_len
) {
    if (!token_ptr) return;
    auto* token = static_cast<ErClifResponseToken*>(token_ptr);
    if (!token->aborted.load(std::memory_order_acquire)) {
        bool expected = false;
        if (token->responded.compare_exchange_strong(expected, true, std::memory_order_acq_rel)) {
            auto* res = token->res.load(std::memory_order_acquire);
            if (res) {
                std::string status_str;
                switch (status) {
                    case 200: status_str = "200 OK"; break;
                    case 201: status_str = "201 Created"; break;
                    case 204: status_str = "204 No Content"; break;
                    case 301: status_str = "301 Moved Permanently"; break;
                    case 302: status_str = "302 Found"; break;
                    case 400: status_str = "400 Bad Request"; break;
                    case 401: status_str = "401 Unauthorized"; break;
                    case 403: status_str = "403 Forbidden"; break;
                    case 404: status_str = "404 Not Found"; break;
                    case 500: status_str = "500 Internal Server Error"; break;
                    default: status_str = std::to_string(status) + " OK"; break;
                }
                res->writeStatus(status_str);
                for (size_t i = 0; i < header_count; ++i) {
                    if (header_keys && header_key_lens && header_vals && header_val_lens &&
                        header_keys[i] && header_vals[i]) {
                        res->writeHeader(
                            std::string_view(header_keys[i], header_key_lens[i]),
                            std::string_view(header_vals[i], header_val_lens[i])
                        );
                    }
                }
                res->end(std::string_view(body ? body : "", body_len));
            }
        }
    }
    token->release();
}

void er_clif_aot_serve(int32_t port, ErAotHttpHandler handler, void* user_data) {
    if (port <= 0) port = 3000;
    auto app = uWS::App();

    struct AotBodyCtx {
        ErClifResponseToken* token;
        std::string method;
        std::string path;
        std::string url;
        std::string query;
        std::string headers;
        std::string body;
    };

    app.any("/*", [handler, user_data](auto* res, auto* req) {
        auto* token = new ErClifResponseToken(res);
        res->onAborted(ErClifAbortHandler(token));

        std::string method(req->getCaseSensitiveMethod());
        std::string path(req->getUrl());
        std::string url(req->getFullUrl());
        std::string query(req->getQuery());
        std::string headers;
        for (auto h : *req) {
            headers.append(h.first.data(), h.first.size());
            headers.push_back(':');
            headers.append(h.second.data(), h.second.size());
            headers.push_back('\n');
        }

        if (method == "GET" || method == "HEAD") {
            if (handler) {
                handler(
                    user_data,
                    token,
                    method.data(), method.size(),
                    path.data(), path.size(),
                    url.data(), url.size(),
                    query.data(), query.size(),
                    headers.data(), headers.size(),
                    nullptr, 0
                );
            } else {
                er_clif_aot_write_response(token, 200, nullptr, nullptr, nullptr, nullptr, 0, "OK", 2);
            }
            return;
        }

        auto ctx = std::make_shared<AotBodyCtx>();
        ctx->token = token;
        ctx->method = std::move(method);
        ctx->path = std::move(path);
        ctx->url = std::move(url);
        ctx->query = std::move(query);
        ctx->headers = std::move(headers);

        res->onData([ctx, handler, user_data](std::string_view chunk, bool isLast) {
            if (ctx->token->aborted.load(std::memory_order_acquire)) return;
            ctx->body.append(chunk.data(), chunk.size());
            if (isLast) {
                if (handler) {
                    handler(
                        user_data,
                        ctx->token,
                        ctx->method.data(), ctx->method.size(),
                        ctx->path.data(), ctx->path.size(),
                        ctx->url.data(), ctx->url.size(),
                        ctx->query.data(), ctx->query.size(),
                        ctx->headers.data(), ctx->headers.size(),
                        ctx->body.data(), ctx->body.size()
                    );
                } else {
                    er_clif_aot_write_response(ctx->token, 200, nullptr, nullptr, nullptr, nullptr, 0, "OK", 2);
                }
            }
        });
    });

    app.listen(port, [port](auto* listen_socket) {
        if (listen_socket) {
            std::printf("[HTTP] Server listening on http://localhost:%d\n", port);
            std::fflush(stdout);
        } else {
            std::fprintf(stderr, "[HTTP] Failed to listen on port %d\n", port);
        }
    });

    app.run();
}

} // extern "C"
