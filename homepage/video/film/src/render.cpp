// Nexus demo film renderer: data-driven (timeline.json + styles.json), CPU ray-traced.
// Look techniques derive from the cpp-3d-styles studies (#507 strip-light reflections, Hermite/eased motion,
// shoulder tonemap). Slabs are analytic rounded boxes; footage plays as emissive textures on them.
//   render <film dir> <style id> <scene id> <from s> <to s> [spp] [width height]  -> RGB24 frames on stdout
#include <algorithm>
#include <atomic>
#include <chrono>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <map>
#include <memory>
#include <string>
#include <thread>
#include <vector>
#define STB_TRUETYPE_IMPLEMENTATION
#include "../vendor/stb_truetype.h"
using namespace std;

constexpr float PI = 3.14159265359f;
inline float clamp1(float x) { return max(0.f, min(x, 1.f)); }
inline float smooth(float x) { x = clamp1(x); return x * x * (3 - 2 * x); }
inline float ramp(float a, float b, float x) { return smooth((x - a) / (b - a)); }
inline float gauss(float x) { return expf(-x * x); }
inline float fres(float x) { float q = 1 - x; return q * q * q * q * q; }
inline float sq(float x) { return x * x; }
struct V {
    float x = 0, y = 0, z = 0;
    V() = default;
    V(float x, float y, float z) : x(x), y(y), z(z) {}
    explicit V(float s) : x(s), y(s), z(s) {}
    V operator+(V b) const { return {x + b.x, y + b.y, z + b.z}; }
    V operator-(V b) const { return {x - b.x, y - b.y, z - b.z}; }
    V operator-() const { return {-x, -y, -z}; }
    V operator*(V b) const { return {x * b.x, y * b.y, z * b.z}; }
    V operator*(float s) const { return {x * s, y * s, z * s}; }
    V& operator+=(V b) { x += b.x; y += b.y; z += b.z; return *this; }
};
inline V operator*(float s, V a) { return a * s; }
inline float dot(V a, V b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
inline V cross(V a, V b) { return {a.y * b.z - a.z * b.y, a.z * b.x - a.x * b.z, a.x * b.y - a.y * b.x}; }
inline float len(V a) { return sqrtf(dot(a, a)); }
inline V unit(V a) { return a * (1.f / max(len(a), 1e-12f)); }
inline V mixv(V a, V b, float t) { return a + (b - a) * t; }
inline float at(V a, int i) { return i == 0 ? a.x : i == 1 ? a.y : a.z; }
inline uint32_t hash32(uint32_t h) { h = (h ^ (h >> 16)) * 0x7feb352dU; h = (h ^ (h >> 15)) * 0x846ca68bU; return h ^ (h >> 16); }
inline float rnd(uint32_t h) { return (hash32(h) >> 8) * (1.f / 16777216.f); }
inline float vnoise(float x, float y) {
    int i = (int)floorf(x), j = (int)floorf(y); float fx = x - i, fy = y - j; fx = fx * fx * (3 - 2 * fx); fy = fy * fy * (3 - 2 * fy);
    auto h = [&](int a, int b) { return rnd(a * 73856093u ^ b * 19349663u) - .5f; };
    return (h(i, j) * (1 - fx) + h(i + 1, j) * fx) * (1 - fy) + (h(i, j + 1) * (1 - fx) + h(i + 1, j + 1) * fx) * fy;
}
// Thin reflected strip light (from study #507): azimuth a, centre height y, half width and length per unit of v.
inline float strip(V q, float a, float y, float width, float length, float blur) {
    float u = q.x * cosf(a) - q.z * sinf(a), v = q.x * sinf(a) + q.z * cosf(a);
    if (v <= 0) return 0;
    return ramp(-blur, blur, width * v - fabsf(u)) * ramp(-blur, blur, length * v - fabsf(q.y - y * v));
}

// ---------------------------------------------------------------- JSON
struct J {
    int t = 0; double n = 0; string s; vector<J> a; vector<pair<string, J>> o;
    const J& operator[](const string& k) const { static J nul; for (auto& p : o) if (p.first == k) return p.second; return nul; }
    const J& operator[](size_t i) const { static J nul; return i < a.size() ? a[i] : nul; }
    bool has(const string& k) const { for (auto& p : o) if (p.first == k) return true; return false; }
    double num(double d = 0) const { return t == 1 ? n : d; }
    string str(const string& d = "") const { return t == 2 ? s : d; }
};
struct JP {
    const char* c;
    void ws() { while (*c == ' ' || *c == '\n' || *c == '\t' || *c == '\r') c++; }
    J val() {
        ws(); J j;
        if (*c == '{') {
            j.t = 4; c++; ws();
            while (*c != '}') { ws(); J k = val(); ws(); c++; J v = val(); j.o.push_back({k.s, v}); ws(); if (*c == ',') c++; ws(); }
            c++;
        } else if (*c == '[') {
            j.t = 3; c++; ws();
            while (*c != ']') { j.a.push_back(val()); ws(); if (*c == ',') c++; ws(); }
            c++;
        } else if (*c == '"') {
            j.t = 2; c++;
            while (*c != '"') { if (*c == '\\') { c++; if (*c == 'n') j.s += '\n';
                    else if (*c == 'u') { unsigned cp = strtoul(string(c + 1, 4).c_str(), nullptr, 16); c += 4;
                        if (cp < 0x80) j.s += (char)cp; else if (cp < 0x800) { j.s += (char)(0xC0 | cp >> 6); j.s += (char)(0x80 | (cp & 63)); }
                        else { j.s += (char)(0xE0 | cp >> 12); j.s += (char)(0x80 | ((cp >> 6) & 63)); j.s += (char)(0x80 | (cp & 63)); } }
                    else j.s += *c; c++; } else j.s += *c++; }
            c++;
        } else if (!strncmp(c, "true", 4)) { j.t = 1; j.n = 1; c += 4; }
        else if (!strncmp(c, "false", 5)) { j.t = 1; j.n = 0; c += 5; }
        else if (!strncmp(c, "null", 4)) { c += 4; }
        else { char* e; j.t = 1; j.n = strtod(c, &e); c = e; }
        return j;
    }
};
string slurp(const string& p, bool must = true) {
    FILE* f = fopen(p.c_str(), "rb"); if (!f) { if (must) { fprintf(stderr, "cannot open %s\n", p.c_str()); exit(1); } return ""; }
    string s; char b[65536]; size_t n; while ((n = fread(b, 1, sizeof b, f)) > 0) s.append(b, n); fclose(f); return s;
}
J loadJson(const string& p) { string s = slurp(p); JP jp{s.c_str()}; return jp.val(); }

// ---------------------------------------------------------------- tracks (keyframes)
float ez(int e, float x) {
    x = clamp1(x);
    switch (e) {
        case 1: return x;
        case 2: return 1 - powf(1 - x, 3.f);
        case 3: return x * x * x;
        case 4: { float c1 = 1.70158f, c3 = c1 + 1; return 1 + c3 * powf(x - 1, 3.f) + c1 * sq(x - 1); }
        case 5: return x < 1 ? 0.f : 1.f;
        default: return x * x * x * (10.f + x * (-15.f + 6.f * x));
    }
}
int easeId(const string& s) { return s == "lin" ? 1 : s == "out" ? 2 : s == "in" ? 3 : s == "back" ? 4 : s == "hold" ? 5 : 0; }
struct Track {
    struct K { float t; vector<float> v; int e; };
    vector<K> k;
    bool empty() const { return k.empty(); }
    static vector<float> nums(const J& j) { vector<float> v; if (j.t == 1) v.push_back((float)j.n); else for (auto& x : j.a) v.push_back((float)x.num()); return v; }
    void load(const J& j) {
        if (j.t == 1 || j.t == 3) k.push_back({0, nums(j), 0});
        else if (j.t == 4) for (auto& x : j["keys"].a) k.push_back({(float)x["t"].num(), nums(x["v"]), easeId(x["e"].str())});
    }
    vector<float> eval(float t) const {
        if (k.empty()) return {};
        if (t <= k[0].t) return k[0].v;
        for (size_t i = 1; i < k.size(); i++) if (t < k[i].t) {
            float u = ez(k[i].e, (t - k[i - 1].t) / (k[i].t - k[i - 1].t));
            vector<float> r = k[i - 1].v;
            for (size_t c = 0; c < r.size() && c < k[i].v.size(); c++) r[c] += (k[i].v[c] - r[c]) * u;
            if (k[i].v.size() > r.size()) r = k[i].v;
            return r;
        }
        return k.back().v;
    }
    float f(float t, float d) const { auto v = eval(t); return v.empty() ? d : v[0]; }
    V v3(float t, V d) const { auto v = eval(t); return v.size() < 3 ? d : V(v[0], v[1], v[2]); }
};

// ---------------------------------------------------------------- textures
struct Tex {
    int ch = 3; vector<int> w, h; vector<vector<uint8_t>> m;
    void mips() {
        while (w.back() > 1 || h.back() > 1) {
            int W = w.back(), H = h.back(), nw = max(1, W / 2), nh = max(1, H / 2);
            vector<uint8_t> d((size_t)nw * nh * ch); const auto& s = m.back();
            for (int y = 0; y < nh; y++) for (int x = 0; x < nw; x++) for (int c = 0; c < ch; c++) {
                int x0 = min(2 * x, W - 1), x1 = min(2 * x + 1, W - 1), y0 = min(2 * y, H - 1), y1 = min(2 * y + 1, H - 1);
                int sum = s[((size_t)y0 * W + x0) * ch + c] + s[((size_t)y0 * W + x1) * ch + c] + s[((size_t)y1 * W + x0) * ch + c] + s[((size_t)y1 * W + x1) * ch + c];
                d[((size_t)y * nw + x) * ch + c] = (sum + 2) >> 2;
            }
            m.push_back(move(d)); w.push_back(nw); h.push_back(nh);
        }
    }
    void init(int W, int H, int c) { ch = c; w = {W}; h = {H}; m.assign(1, vector<uint8_t>((size_t)W * H * c)); }
    int levels() const { return (int)m.size(); }
    inline void px(int L, int x, int y, float* o) const {
        x = max(0, min(x, w[L] - 1)); y = max(0, min(y, h[L] - 1));
        const uint8_t* p = &m[L][((size_t)y * w[L] + x) * ch];
        for (int c = 0; c < ch; c++) o[c] = p[c] * (1.f / 255.f);
    }
    void bilinear(int L, float u, float v, float* o) const {
        float fx = u * w[L] - .5f, fy = v * h[L] - .5f; int x = (int)floorf(fx), y = (int)floorf(fy); float ax = fx - x, ay = fy - y;
        float a[4], b[4], c[4], d[4]; px(L, x, y, a); px(L, x + 1, y, b); px(L, x, y + 1, c); px(L, x + 1, y + 1, d);
        for (int i = 0; i < ch; i++) o[i] = (a[i] * (1 - ax) + b[i] * ax) * (1 - ay) + (c[i] * (1 - ax) + d[i] * ax) * ay;
    }
    void bicubic(float u, float v, float* o) const {
        float fx = u * w[0] - .5f, fy = v * h[0] - .5f; int x = (int)floorf(fx), y = (int)floorf(fy); float tx = fx - x, ty = fy - y;
        auto wt = [](float t, float* k) {  // Catmull-Rom
            float t2 = t * t, t3 = t2 * t;
            k[0] = -.5f * t3 + t2 - .5f * t; k[1] = 1.5f * t3 - 2.5f * t2 + 1; k[2] = -1.5f * t3 + 2 * t2 + .5f * t; k[3] = .5f * t3 - .5f * t2;
        };
        float kx[4], ky[4]; wt(tx, kx); wt(ty, ky);
        for (int i = 0; i < ch; i++) o[i] = 0;
        for (int j = 0; j < 4; j++) for (int i = 0; i < 4; i++) { float p[4]; px(0, x - 1 + i, y - 1 + j, p); float wgt = kx[i] * ky[j]; for (int c = 0; c < ch; c++) o[c] += p[c] * wgt; }
        for (int c = 0; c < ch; c++) o[c] = max(0.f, min(o[c], 1.f));
    }
    // lod = log2(texels per sample footprint)
    void sample(float u, float v, float lod, float* o) const {
        if (lod < .25f) { bicubic(u, v, o); return; }
        lod = min(lod, (float)levels() - 1.001f); int L = (int)lod; float f = lod - L;
        float a[4], b[4]; bilinear(L, u, v, a); bilinear(L + 1, u, v, b);
        for (int i = 0; i < ch; i++) o[i] = a[i] + (b[i] - a[i]) * f;
    }
};

// ---------------------------------------------------------------- text
struct Font {
    vector<unsigned char> d; stbtt_fontinfo f;
    bool load(const string& p) { string s = slurp(p, false); if (s.empty()) return false; d.assign(s.begin(), s.end()); return stbtt_InitFont(&f, d.data(), stbtt_GetFontOffsetForIndex(d.data(), 0)); }
};
string fontDir;
map<string, unique_ptr<Font>> fonts;
Font& getFont(const string& n) {
    auto& p = fonts[n];
    if (!p) { p.reset(new Font); string path = fontDir + "/" + n; if (!p->load(path + ".otf") && !p->load(path + ".ttf")) { fprintf(stderr, "font %s missing\n", n.c_str()); exit(1); } }
    return *p;
}
vector<int> utf8(const string& s) {
    vector<int> r;
    for (size_t i = 0; i < s.size();) {
        unsigned char c = s[i]; int cp, n;
        if (c < 0x80) { cp = c; n = 1; } else if (c < 0xE0) { cp = c & 31; n = 2; } else if (c < 0xF0) { cp = c & 15; n = 3; } else { cp = c & 7; n = 4; }
        for (int k = 1; k < n && i + k < s.size(); k++) cp = (cp << 6) | (s[i + k] & 63);
        r.push_back(cp); i += n;
    }
    return r;
}
struct Bmp { int w, h; vector<float> p; Bmp(int w, int h) : w(w), h(h), p((size_t)w * h * 4, 0.f) {} };
float textWidth(Font& F, const string& s, float px, float track) {
    float sc = stbtt_ScaleForMappingEmToPixels(&F.f, px), x = 0;
    for (int cp : utf8(s)) { int adv, lsb; stbtt_GetCodepointHMetrics(&F.f, cp, &adv, &lsb); x += adv * sc + track * px; }
    return x;
}
void drawText(Bmp& b, Font& F, const string& s, float x, float base, float px, float track, V col) {
    float sc = stbtt_ScaleForMappingEmToPixels(&F.f, px);
    for (int cp : utf8(s)) {
        int adv, lsb, w, h, xo, yo; stbtt_GetCodepointHMetrics(&F.f, cp, &adv, &lsb);
        float sx = x - floorf(x);
        unsigned char* bm = stbtt_GetCodepointBitmapSubpixel(&F.f, sc, sc, sx, 0, cp, &w, &h, &xo, &yo);
        for (int j = 0; j < h; j++) for (int i = 0; i < w; i++) {
            int X = (int)floorf(x) + xo + i, Y = (int)roundf(base) + yo + j; if (X < 0 || Y < 0 || X >= b.w || Y >= b.h) continue;
            float a = bm[j * w + i] / 255.f; float* q = &b.p[((size_t)Y * b.w + X) * 4];
            q[0] = col.x * a + q[0] * (1 - a); q[1] = col.y * a + q[1] * (1 - a); q[2] = col.z * a + q[2] * (1 - a); q[3] = a + q[3] * (1 - a);
        }
        if (bm) stbtt_FreeBitmap(bm, nullptr);
        x += adv * sc + track * px;
    }
}
shared_ptr<Tex> bmpTex(const Bmp& b) {
    auto t = make_shared<Tex>(); t->init(b.w, b.h, 4);
    for (size_t i = 0; i < b.p.size(); i++) t->m[0][i] = (uint8_t)(clamp1(b.p[i]) * 255.f + .5f);
    t->mips(); return t;
}

// ---------------------------------------------------------------- footage
struct Reader {
    string path; int w = 0, h = 0, dw = 0, dh = 0; FILE* pipe = nullptr; long pos = 0, curIdx = -1; vector<uint8_t> cur;
    void probe() {
        string cmd = "ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0 '" + path + "'";
        FILE* p = popen(cmd.c_str(), "r"); if (p) { if (fscanf(p, "%d,%d", &w, &h) != 2) w = h = 0; pclose(p); }
        if (!w) { fprintf(stderr, "cannot probe %s\n", path.c_str()); exit(1); }
        int cap = getenv("NEXUS_TEX_MAX") ? atoi(getenv("NEXUS_TEX_MAX")) : 0;
        dw = w; dh = h;
        if (cap > 0 && (w > cap || h > cap)) {
            float s = (float)cap / (float)max(w, h);
            dw = max(2, (int)lroundf(w * s)); dh = max(2, (int)lroundf(h * s));
        }
        cur.resize((size_t)dw * dh * 3);
    }
    void setTarget(int tw, int th) {
        if (tw <= 0 || th <= 0) return;
        dw = tw; dh = th; cur.resize((size_t)dw * dh * 3);
        if (pipe) { pclose(pipe); pipe = nullptr; pos = 0; curIdx = -1; }
    }
    void open(long idx) {
        if (pipe) pclose(pipe);
        char cmd[2048];
        if (dw != w || dh != h)
            snprintf(cmd, sizeof cmd, "ffmpeg -v error -nostdin -ss %.6f -i '%s' -an -vf scale=%d:%d:flags=lanczos -f rawvideo -pix_fmt rgb24 -", idx / 60.0, path.c_str(), dw, dh);
        else
            snprintf(cmd, sizeof cmd, "ffmpeg -v error -nostdin -ss %.6f -i '%s' -an -f rawvideo -pix_fmt rgb24 -", idx / 60.0, path.c_str());
        pipe = popen(cmd, "r"); pos = idx;
    }
    bool get(long idx) {
        if (idx == curIdx) return true;
        if (!pipe || idx < pos || idx > pos + 90) open(idx);
        while (pos <= idx) {
            if (fread(cur.data(), 1, cur.size(), pipe) != cur.size()) return false;
            curIdx = pos++;
        }
        return true;
    }
};

// ---------------------------------------------------------------- style
struct Strip { float az, y, w, len, blur, k, sweepAmp, sweepFreq, phase; V col; };
struct Style {
    string name; V bg, bgEdge, floorBase, bodyDiff, keyDir, fresCol, bezel, ink, muted, accent, success, lineCol, nodeFill, spillCol;
    float floorNear = .3f, f0 = .05f, refl = 1, decay = 3, rough = .03f, ripple = 0, floorEnv = 0, shadow = 0, spill = 0, diffBase = .02f, diffKey = .05f,
          metal = 1, fresK = .3f, bev = .03f, bloom = .8f, knee = .715f, floorFuzz = .25f, screenGain = 1, wet = 0, sunK = 0, shadowDepth = .85f, lift = 0, desat = 0, dust = 0, halo = 0, vig = 0, grain = 0, apertureK = 1, sunBody = 0, sunFloor = 0, sway = 1, lightBg = 0, backdropA = 1, monoAccent = 0;
    V sunCol = V(1.f, .96f, .88f);
    vector<Strip> env;
    static V c3(const J& j, V d) { return j.a.size() >= 3 ? V((float)j.a[0].num(), (float)j.a[1].num(), (float)j.a[2].num()) : d; }
    void load(const J& j) {
        name = j["name"].str();
        bg = c3(j["bg"], V(.043f)); bgEdge = c3(j["bgEdge"], bg); floorBase = c3(j["floorBase"], bg); bodyDiff = c3(j["bodyDiff"], V(.94f));
        keyDir = unit(c3(j["keyDir"], V(-.4f, .9f, .5f))); fresCol = c3(j["fresCol"], V(.86f)); bezel = c3(j["bezel"], V(.01f));
        ink = c3(j["ink"], V(1.f)); muted = c3(j["muted"], V(.62f)); accent = c3(j["accent"], V(1.f));
        success = c3(j["success"], V(.86f)); lineCol = c3(j["line"], accent); nodeFill = c3(j["nodeFill"], V(.085f));
        spillCol = c3(j["spillCol"], V(1.f)); sunCol = c3(j["sunCol"], sunCol);
        auto F = [&](const char* k, float& d) { if (j.has(k)) d = (float)j[k].num(); };
        F("floorNear", floorNear); F("f0", f0); F("refl", refl); F("decay", decay); F("rough", rough); F("ripple", ripple); F("floorEnv", floorEnv);
        F("shadow", shadow); F("spill", spill); F("diffBase", diffBase); F("diffKey", diffKey); F("metal", metal); F("fresK", fresK); F("bev", bev);
        F("bloom", bloom); F("knee", knee); F("floorFuzz", floorFuzz); F("screenGain", screenGain); F("sunK", sunK); F("shadowDepth", shadowDepth); F("lift", lift); F("desat", desat); F("dust", dust); F("halo", halo); F("vig", vig); F("grain", grain); F("apertureK", apertureK); F("sunBody", sunBody); F("sunFloor", sunFloor); F("sway", sway); F("lightBg", lightBg); F("backdropA", backdropA); F("wet", wet); F("monoAccent", monoAccent);
        for (auto& s : j["env"].a) env.push_back({(float)s["az"].num(), (float)s["y"].num(), (float)s["w"].num(), (float)s["len"].num(), (float)s["blur"].num(),
            (float)s["k"].num(), (float)s["sweep"].num(), (float)s["freq"].num(1), (float)s["phase"].num(), c3(s["col"], V(1.f))});
    }
    V named(const string& n, V d) const {
        return n == "ink" ? ink : n == "muted" ? muted : n == "accent" ? accent : n == "success" ? success : n == "line" ? lineCol : d;
    }
    V envLight(V ref, float fuzz, float T) const {
        V o;
        for (auto& s : env) o += s.col * (s.k * strip(ref, s.az + s.sweepAmp * sinf(s.sweepFreq * T + s.phase), s.y, s.w, s.len, s.blur + fuzz));
        return o;
    }
} S;

// ---------------------------------------------------------------- scene objects
struct ClipSeg { string clip; float at, dur, in; };
struct Obj {
    string type, id, text, font, align, full, colorLight; bool backdrop = false, mono = true; float typeT0 = -1, cps = 0; int typeN = -1; Track p, r, s, a, draw, pts; V size; float thick = .07f, bez = .035f, rad = .05f, em = 1, track = 0, glow = 0, width = .012f;
    string color; vector<ClipSeg> clips; vector<unique_ptr<Reader>> readers; shared_ptr<Tex> tex; int srcW = 1920; V col;
    bool hasAnim = false; float animT0 = 0, animAssemble = .55f, animSweepT0 = .8f, animSweepDur = .9f, animFlashT0 = 1.8f, animFlashDur = .16f, animFlash2T0 = -1, animFlash2Dur = 0;
    // live state
    shared_ptr<Tex> live; long liveSeg = -1, liveIdx = -1; float avg[3] = {0, 0, 0};
};
struct Pose { V c, ax[3]; float s; };
Pose poseOf(const Obj& o, float t) {
    V r = o.r.v3(t, V(0.f)) * (PI / 180.f); float cx = cosf(r.x), sx = sinf(r.x), cy = cosf(r.y), sy = sinf(r.y), cz = cosf(r.z), sz = sinf(r.z);
    // R = Ry * Rx * Rz
    V e[3] = {V(1, 0, 0), V(0, 1, 0), V(0, 0, 1)}; Pose P; P.c = o.p.v3(t, V(0.f)); P.s = o.s.f(t, 1.f);
    for (int i = 0; i < 3; i++) {
        V v = e[i];
        v = V(v.x * cz - v.y * sz, v.y * cz + v.x * sz, v.z);
        v = V(v.x, v.y * cx - v.z * sx, v.y * sx + v.z * cx);
        v = V(v.x * cy + v.z * sy, v.y, v.z * cy - v.x * sy);
        P.ax[i] = v;
    }
    return P;
}
struct CamKey { float t; int e; V eye, look; float width; };
struct Scene {
    string id; float start = 0, dur = 0; vector<unique_ptr<Obj>> objs; vector<CamKey> cam; bool authored = false;
    float bloom = -1, aperture = -1, grain = -1, halo = -1, fadeOut = 0;
};
struct Caption { float t, dur; string text, style; float typeDur = 0, y = -1; };

// ---------------------------------------------------------------- frame data
struct Box { V c, ax[3], h; int kind; const Tex* tex; float bez, rad, a, inW, inH; V emit; float glow; V avg; };
struct Card { V c, u, v, n; float hw, hh; const Tex* tex; V tint; float a, glow; };
struct Hit { float t = 1e30f; int idx = -1; V pl; int fa = 0; float fs = 1; bool floor = false; };
struct Ctx {
    vector<Box> boxes; vector<Card> cards; V eye, fwd, right, up; float focal, pixAng, T; int W, H, spp;
};

bool hitBox(const Box& b, V ro, V rd, float tmax, float& t, V& pl, int& fa, float& fs) {
    V o = ro - b.c; float oo[3] = {dot(o, b.ax[0]), dot(o, b.ax[1]), dot(o, b.ax[2])}, dd[3] = {dot(rd, b.ax[0]), dot(rd, b.ax[1]), dot(rd, b.ax[2])}, hh[3] = {b.h.x, b.h.y, b.h.z};
    float tn = -1e30f, tf = 1e30f; int f = 0; float sgn = 1;
    for (int i = 0; i < 3; i++) {
        if (fabsf(dd[i]) < 1e-9f) { if (fabsf(oo[i]) > hh[i]) return false; continue; }
        float inv = 1 / dd[i], t0 = (-hh[i] - oo[i]) * inv, t1 = (hh[i] - oo[i]) * inv; float s0 = -1;
        if (t0 > t1) { swap(t0, t1); s0 = 1; }
        if (t0 > tn) { tn = t0; f = i; sgn = s0; }
        tf = min(tf, t1); if (tn > tf) return false;
    }
    if (tn < 1e-4f || tn > tmax) return false;
    t = tn; fa = f; fs = sgn; pl = V(oo[0] + dd[0] * tn, oo[1] + dd[1] * tn, oo[2] + dd[2] * tn); return true;
}


// ---------------------------------------------------------------- daylight gobo: animated procedural palm leaves
struct Gobo { int w = 0, h = 0; float x0 = -1.5f, y0 = -.8f, ppu = 300.f; vector<uint8_t> m; } G;
void buildGobo(float T) {
    if (S.sunK <= 0) return;
    if (!G.w) { G.w = (int)(7.5f * G.ppu); G.h = (int)(4.6f * G.ppu); }
    G.m.assign((size_t)G.w * G.h, 0);
    struct Frond { float ox, oy, ang, curl, len, f, ph, leaf; };
    static const Frond fr[] = {{5.3f, 3.5f, -2.55f, .10f, 4.0f, .27f, 0.f, .62f}, {4.4f, 4.0f, -2.05f, .12f, 4.2f, .31f, 1.7f, .58f}, {5.8f, 2.2f, -2.95f, .08f, 3.4f, .23f, 3.1f, .55f},
                              {2.6f, 4.3f, -1.85f, .16f, 3.6f, .35f, 4.4f, .6f}, {5.0f, 4.4f, -2.3f, .14f, 5.6f, .21f, 2.4f, .66f}};
    auto stamp = [&](V a, float ang, float L, float Wmax) {
        float ca = cosf(ang), sa = sinf(ang); int rx0 = (int)((a.x - L - G.x0) * G.ppu) - 2, rx1 = (int)((a.x + L - G.x0) * G.ppu) + 2, ry0 = (int)((a.y - L - G.y0) * G.ppu) - 2, ry1 = (int)((a.y + L - G.y0) * G.ppu) + 2;
        for (int y = max(0, ry0); y < min(G.h, ry1); y++) for (int x = max(0, rx0); x < min(G.w, rx1); x++) {
            float wx = G.x0 + (x + .5f) / G.ppu - a.x, wy = G.y0 + (y + .5f) / G.ppu - a.y, sl = wx * ca + wy * sa, wd = -wx * sa + wy * ca;
            if (sl < 0 || sl > L) continue; float u = sl / L, hw = Wmax * powf(sinf(PI * powf(u, .8f)), .85f);
            float cov = clamp1(.5f + (hw - fabsf(wd)) * G.ppu * .8f); uint8_t v = (uint8_t)(cov * 255.f); uint8_t& d = G.m[(size_t)y * G.w + x]; if (v > d) d = v;
        }
    };
    for (auto& f : fr) {
        float ang = f.ang + .045f * S.sway * sinf(2 * PI * f.f * T + f.ph); V p(f.ox, f.oy, 0); int n = 22;
        for (int i = 0; i < n; i++) {
            float ds = f.len / n; float ang2 = ang + f.curl * (i * ds) * .5f; V q = p + V(cosf(ang2), sinf(ang2), 0) * ds;
            float u = (i + .5f) / n; float L = f.leaf * .75f * powf(sinf(PI * (.12f + .88f * u)), .6f) * (1.f - .35f * u);
            if (i > 1) for (int side = -1; side <= 1; side += 2) {
                float flutter = .07f * S.sway * sinf(2 * PI * (f.f * 1.7f) * T + f.ph + i * .7f + side);
                stamp(p, ang2 + side * (.95f - .25f * u + flutter) + side * -.0f, L, .04f * (1.f - .3f * u));
            }
            stamp(p, ang2, ds * 1.15f, .012f); p = q;
        }
    }
}
float sunAt(V P) {
    if (S.sunK <= 0) return 0;
    float gx = P.x + .15f * P.z, gy = P.y + .1f * P.z, fx = (gx - G.x0) * G.ppu - .5f, fy = (gy - G.y0) * G.ppu - .5f, m = 0;
    int x = (int)floorf(fx), y = (int)floorf(fy);
    if (x >= 0 && y >= 0 && x + 1 < G.w && y + 1 < G.h) { float ax = fx - x, ay = fy - y; const uint8_t* q = &G.m[(size_t)y * G.w + x];
        m = ((q[0] * (1 - ax) + q[1] * ax) * (1 - ay) + (q[G.w] * (1 - ax) + q[G.w + 1] * ax) * ay) / 255.f; }
    float wash = .3f + .7f * smooth((-P.x * .7f + P.y * .5f) / 5.f + .55f);
    return wash * (1 - S.shadowDepth * m);
}
float dustAt(float x, float y) {
    const float cell = .11f; int ix = (int)floorf(x / cell), iy = (int)floorf(y / cell); uint32_t h = hash32(ix * 7919u + iy * 104729u + 3u);
    float fx = x / cell - ix, fy = y / cell - iy, r = rnd(h), v = 0;
    if (r < .05f) { float cx = .3f + .4f * rnd(h ^ 11u), cy = .3f + .4f * rnd(h ^ 22u), rad = (.012f + .02f * rnd(h ^ 33u)); float d = len(V(fx - cx, fy - cy, 0)); v = clamp1(1.f - d / rad) * (.6f + .4f * rnd(h ^ 44u)); }
    else if (r < .062f) { float cx = .5f, cy = .5f, a = rnd(h ^ 55u) * PI, ca = cosf(a), sa = sinf(a), dx = fx - cx, dy = fy - cy, sl = dx * ca + dy * sa, wd = -dx * sa + dy * ca;
        float bend = .25f * sl * sl * (rnd(h ^ 66u) - .5f) * 8; v = fabsf(sl) < .35f ? clamp1(1.f - fabsf(wd - bend) / .012f) * .55f : 0.f; }
    return v;
}

V shoulder(V c) {
    auto f = [](float x, float k) { return x > k ? k + (1 - k) * (1 - expf((k - x) / (1 - k))) : x; };
    return {f(c.x, S.knee), f(c.y, S.knee), f(c.z, S.knee)};
}

V trace(const Ctx& C, V ro, V rd, float fp0, float spread, int depth, V* glow, float* tHit);

V shadeBox(const Ctx& C, const Box& b, V pl, int fa, float fs, V rd, float t, float fp, int depth, V* glow) {
    float hh[3] = {b.h.x, b.h.y, b.h.z}, pp[3] = {pl.x, pl.y, pl.z};
    if (b.kind == 2) { if (glow) *glow += b.emit * b.glow; return b.emit * b.a; }
    float nl[3] = {0, 0, 0}; nl[fa] = fs;
    for (int j = 0; j < 3; j++) if (j != fa) {
        float d = hh[j] - fabsf(pp[j]), w = clamp1(1 - d / S.bev); nl[j] = (pp[j] > 0 ? 1.f : -1.f) * w * sqrtf(w) * 1.0f;
    }
    V n = unit(b.ax[0] * nl[0] + b.ax[1] * nl[1] + b.ax[2] * nl[2]), view = -rd;
    float facing = clamp1(dot(n, view)); V col; float scr = 0;
    if (b.kind == 1 && fa == 2 && fs > 0) {
        float qx = fabsf(pl.x) - (b.inW - b.rad), qy = fabsf(pl.y) - (b.inH - b.rad);
        float d = len(V(max(qx, 0.f), max(qy, 0.f), 0)) + min(max(qx, qy), 0.f) - b.rad;
        scr = clamp1(.5f - d / max(fp, 1e-6f));
        if (scr > 0) {
            float u = (pl.x + b.inW) / (2 * b.inW), v = (b.inH - pl.y) / (2 * b.inH), o[4];
            float lod = log2f(max(fp * b.tex->w[0] / (2 * b.inW) / max(fabsf(dot(rd, b.ax[2])), .15f), 1e-6f));
            b.tex->sample(max(0.f, min(u, 1.f)), max(0.f, min(v, 1.f)), lod, o);
            col = V(o[0], o[1], o[2]) * (S.screenGain * b.a);
            if (S.backdropA < 1.f) col = mixv(S.bg, V(o[0], o[1], o[2]) * S.screenGain, b.a);
            if (S.sunK > 0) {
                V P = b.c + b.ax[0] * pl.x + b.ax[1] * pl.y + b.ax[2] * pl.z; float l = col.x * .3f + col.y * .59f + col.z * .11f;
                col = mixv(col, V(l), S.desat); col = V(S.lift) + col * S.screenGain; float sun = sunAt(P);
                col += S.sunCol * (S.sunK * sun * .3f); col += S.sunCol * (dustAt(pl.x + 3.7f, pl.y + 1.3f) * S.dust * (.15f + sun * S.sunK * 2.2f));
                col = col * (1.f + .03f * vnoise(pl.x * 900.f, pl.y * 900.f));
                if (glow) *glow += V(max(col.x - .5f, 0.f), max(col.y - .5f, 0.f), max(col.z - .5f, 0.f)) * S.halo;
            }
        }
    }
    if (scr < 1) {
        V body;
        if (b.kind == 1) {
            // Screens are just the UI: a very subtle dark frame/edge for depth, no bright rim.
            float key = ramp(-.5f, .9f, dot(n, S.keyDir));
            float edge = .0055f + .0055f * key;
            body = S.bezel * (edge / max(S.bezel.x, 1e-4f)) + S.bodyDiff * (S.diffBase * .12f + S.diffKey * .08f * key);
            body = shoulder(body);
        } else {
            V ref = n * (2 * dot(n, view)) - view;
            float key = ramp(-.5f, .9f, dot(n, S.keyDir));
            body = S.bodyDiff * (S.diffBase + S.diffKey * key);
            body += S.envLight(ref, .07f, C.T) * S.metal + S.fresCol * (fres(facing) * S.fresK * .5f);
            if (S.sunK > 0 && S.sunBody > 0) { V P = b.c + b.ax[0] * pl.x + b.ax[1] * pl.y + b.ax[2] * pl.z; body = body * (1.f + S.sunBody * S.sunK * sunAt(P)); }
            body = shoulder(body);
        }
        body = mixv(S.bg, body, b.a);
        col = col + body * (1 - scr);
    }
    return col;
}

V avgSpill(const Ctx& C, V P) {
    V s;
    for (auto& b : C.boxes) if (b.kind == 1) {
        float dx = P.x - b.c.x, dz = P.z - b.c.z; float d2 = (dx * dx + dz * dz) / (b.h.x * b.h.x + .01f);
        float hgt = max(b.c.y - b.h.y, 0.f);
        s += b.avg * (expf(-d2 * .9f) * expf(-hgt * .6f) * b.a);
    }
    return s * S.spill;
}

V shadeFloor(const Ctx& C, V P, V rd, float t, float fp, int depth, V* glow) {
    float cosv = clamp1(-rd.y); float F = S.f0 + (1 - S.f0) * fres(cosv);
    V ref(rd.x, -rd.y, rd.z);
    if (S.ripple > 0) ref = unit(ref + V(vnoise(P.x * 6, P.z * 1.1f) * S.ripple, 0, vnoise(P.x * 1.3f, P.z * 11.f) * S.ripple * .8f));
    float th = 1e30f; V rc;
    if (depth == 0) rc = trace(C, P + V(0, 1e-3f, 0), ref, 0, C.pixAng + S.rough, depth + 1, nullptr, &th);
    V horiz = P - C.eye; float dist = sqrtf(sq(horiz.x) + sq(horiz.z));
    V base = S.floorBase * (S.floorNear + (1 - S.floorNear) * ramp(1.5f, 16.f, dist));
    if (S.sunFloor > 0) base = base * (1.f + S.sunFloor * sunAt(P));
    if (S.shadow > 0) {
        float ao = 0;
        for (auto& b : C.boxes) if (b.kind == 1) { float dx = P.x - b.c.x, dz = P.z - b.c.z, hx = b.h.x * .9f, hz = max(b.h.z, .1f);
            float ex = max(fabsf(dx) - hx, 0.f), ez2 = max(fabsf(dz) - hz, 0.f); float d2 = ex * ex + ez2 * ez2; float hgt = max(b.c.y - b.h.y, 0.f);
            ao = max(ao, expf(-d2 / (.5f + hgt * .9f)) * (1.f / (1.f + hgt * 1.2f)) * b.a); }
        base = base * (1 - S.shadow * ao);
    }
    V out = base + rc * (F * S.refl * expf(-(th > 1e20f ? 1e3f : th) / S.decay));
    if (S.floorEnv > 0) out += S.envLight(ref, S.floorFuzz, C.T) * (F * S.floorEnv + .02f * S.floorEnv);
    if (S.spill > 0) out += avgSpill(C, P);
    return out;
}

V trace(const Ctx& C, V ro, V rd, float fp0, float spread, int depth, V* glow, float* tHit) {
    Hit h; V col;
    for (size_t i = 0; i < C.boxes.size(); i++) { float t; V pl; int fa; float fs; if (hitBox(C.boxes[i], ro, rd, h.t, t, pl, fa, fs)) { h.t = t; h.idx = (int)i; h.pl = pl; h.fa = fa; h.fs = fs; } }
    if (rd.y < -1e-5f) { float t = -ro.y / rd.y; if (t > 1e-4f && t < h.t) { h = Hit(); h.t = t; h.floor = true; } }
    if (h.idx >= 0) col = shadeBox(C, C.boxes[h.idx], h.pl, h.fa, h.fs, rd, h.t, fp0 + h.t * spread, depth, glow);
    else if (h.floor) col = shadeFloor(C, ro + rd * h.t, rd, h.t, fp0 + h.t * spread, depth, glow);
    else if (depth == 0) {
        float q = sq(dot(rd, C.right) * 2.2f) + sq(dot(rd, C.up) * 3.f); col = mixv(S.bg, S.bgEdge, clamp1(1 - expf(-q * .8f)));
    }
    if (tHit) *tHit = h.t;
    // cards: transparent, composited far to near
    int ids[24], n = 0; float ts[24];
    for (size_t i = 0; i < C.cards.size() && n < 24; i++) {
        const Card& c = C.cards[i]; float dn = dot(rd, c.n); if (fabsf(dn) < 1e-6f) continue;
        float t = dot(c.c - ro, c.n) / dn; if (t < 1e-4f || t > h.t) continue;
        V P = ro + rd * t - c.c; float x = dot(P, c.u), y = dot(P, c.v); if (fabsf(x) > c.hw || fabsf(y) > c.hh) continue;
        int k = n++; ids[k] = (int)i; ts[k] = t;
    }
    for (int a = 1; a < n; a++) for (int b = a; b > 0 && ts[b] > ts[b - 1]; b--) { swap(ts[b], ts[b - 1]); swap(ids[b], ids[b - 1]); }
    for (int k = 0; k < n; k++) {
        const Card& c = C.cards[ids[k]]; V P = ro + rd * ts[k] - c.c; float u = dot(P, c.u) / (2 * c.hw) + .5f, v = .5f - dot(P, c.v) / (2 * c.hh), o[4];
        float lod = log2f(max((fp0 + ts[k] * spread) * c.tex->w[0] / (2 * c.hw) / max(fabsf(dot(rd, c.n)), .15f), 1e-6f));
        c.tex->sample(u, v, lod, o);
        V pm = V(o[0], o[1], o[2]) * c.tint * c.a; float al = o[3] * c.a;
        col = col * (1 - al) + pm; if (glow) *glow += pm * c.glow;
    }
    return col;
}

// ---------------------------------------------------------------- film
J TL; Scene scene; vector<Caption> caps; string filmDir;

Track track(const J& j, const char* k) { Track t; t.load(j[k]); return t; }
void loadScene(const string& id) {
    for (auto& sj : TL["scenes"].a) if (sj["id"].str() == id) {
        scene.id = id; scene.start = (float)sj["start"].num(); scene.dur = (float)sj["duration"].num(); scene.authored = sj.has("objects");
        if (sj.has("bloom")) scene.bloom = (float)sj["bloom"].num();
        if (sj.has("aperture")) scene.aperture = (float)sj["aperture"].num();
        if (sj.has("grain")) scene.grain = (float)sj["grain"].num();
        if (sj.has("halo")) scene.halo = (float)sj["halo"].num();
        if (sj.has("fadeOut")) scene.fadeOut = (float)sj["fadeOut"].num(0);
        for (auto& oj : sj["objects"].a) {
            auto o = make_unique<Obj>(); o->type = oj["type"].str(); o->id = oj["id"].str(); o->text = oj["text"].str(); o->full = o->text; o->typeT0 = oj.has("typeAt") ? (float)oj["typeAt"].num() : -1.f; o->cps = (float)oj["cps"].num(24); o->font = oj["font"].str("OpenMono-Medium");
            o->align = oj["align"].str("c"); o->p = track(oj, "p"); o->r = track(oj, "r"); o->s = track(oj, "s"); o->a = track(oj, "a"); o->draw = track(oj, "draw"); o->pts = track(oj, "pts");
            auto sz = Track::nums(oj["size"]); if (sz.size() >= 2) o->size = V(sz[0], sz[1], 0);
            o->thick = (float)oj["thick"].num(.07); o->bez = (float)oj["bez"].num(.035); o->rad = (float)oj["rad"].num(.05); o->em = (float)oj["em"].num(1);
            o->track = (float)oj["tracking"].num(o->type == "node" ? .12 : 0); o->glow = (float)oj["glow"].num(0); o->width = (float)oj["width"].num(.012); o->color = oj["color"].str("ink"); o->colorLight = oj["colorLight"].str(); o->backdrop = oj["backdrop"].num(0) != 0; o->mono = oj["mono"].num(1) != 0;
            if (oj.has("anim")) { auto& aj = oj["anim"]; o->hasAnim = true; o->animT0 = (float)aj["t0"].num(0); o->animAssemble = (float)aj["assemble"].num(.55); o->animSweepT0 = (float)aj["sweep"].num(.8); o->animSweepDur = (float)aj["sweepDur"].num(.9); o->animFlashT0 = (float)aj["flash"].num(1.8); o->animFlashDur = (float)aj["flashDur"].num(.16);
                o->animFlash2T0 = (float)aj["flash2"].num(-1); o->animFlash2Dur = (float)aj["flash2Dur"].num(0); }
            for (auto& c : oj["clips"].a) {
                o->clips.push_back({c["clip"].str(), (float)c["at"].num(), (float)c["dur"].num(), (float)c["in"].num()});
                auto r = make_unique<Reader>(); r->path = filmDir + "/../footage/clips/" + c["clip"].str() + ".mp4"; r->probe(); o->srcW = r->w; o->readers.push_back(move(r));
            }
            scene.objs.push_back(move(o));
        }
        auto find = [&](const string& id) -> Obj* { for (auto& o : scene.objs) if (o->id == id) return o.get(); return nullptr; };
        for (auto& kj : sj["camera"].a) {
            CamKey k; k.t = (float)kj["t"].num(); k.e = easeId(kj["e"].str());
            if (kj.has("focus")) {
                Obj* o = find(kj["focus"].str()); if (!o) { fprintf(stderr, "no focus object %s\n", kj["focus"].str().c_str()); exit(1); }
                float tp = (float)kj["at"].num(k.t); Pose P = poseOf(*o, tp);
                float uu = (float)kj["uv"][0].num(.5), vv = (float)kj["uv"][1].num(.5);
                float W = o->size.x * P.s, H = o->size.y * P.s;
                float srcw = (float)kj["srcw"].num(1150);
                float sx = (float)o->srcW / max(srcw, 1.f);
                float sy = sx * ((H / W) / (9.f / 16.f));
                float lx = uu, ly = vv;
                float px = kj.has("frame") ? (float)kj["frame"][0].num(.5) : .5f;
                if (kj.has("safeBottom")) {
                    float safe = (float)kj["safeBottom"].num(.85);
                    lx = uu - (px - .5f) / sx;
                    ly = 1.f - (safe - .5f) / sy;
                } else if (kj.has("frame")) {
                    float py = (float)kj["frame"][1].num(.5);
                    lx = uu - (px - .5f) / sx;
                    ly = vv - (py - .5f) / sy;
                }
                k.look = P.c + P.ax[0] * ((lx - .5f) * W) + P.ax[1] * ((.5f - ly) * H);
                k.width = srcw / o->srcW * W;
                float yaw = (float)kj["yaw"].num(0) * PI / 180, pit = (float)kj["pitch"].num(0) * PI / 180, dist = (float)kj["dist"].num(2.4) * k.width;
                V dir = P.ax[2] * (cosf(yaw) * cosf(pit)) + P.ax[0] * (sinf(yaw) * cosf(pit)) + P.ax[1] * sinf(pit);
                k.eye = k.look + dir * dist;
            } else {
                auto e = Track::nums(kj["eye"]), l = Track::nums(kj["look"]); k.eye = V(e[0], e[1], e[2]); k.look = V(l[0], l[1], l[2]); k.width = (float)kj["width"].num(7.4);
            }
            scene.cam.push_back(k);
        }
        return;
    }
    fprintf(stderr, "no scene %s\n", id.c_str()); exit(1);
}

void camAt(float t, V& eye, V& look, float& width) {
    auto& k = scene.cam;
    if (k.empty()) { eye = V(0, 1.2f, 10); look = V(0, 1.2f, 0); width = 7.4f; return; }
    int i = 0; while (i + 1 < (int)k.size() && t >= k[i + 1].t) i++;
    if (i + 1 >= (int)k.size() || t <= k[i].t) { eye = k[i].eye; look = k[i].look; width = k[i].width; return; }
    float u = ez(k[i + 1].e, (t - k[i].t) / (k[i + 1].t - k[i].t));
    eye = mixv(k[i].eye, k[i + 1].eye, u); look = mixv(k[i].look, k[i + 1].look, u); width = expf(logf(k[i].width) * (1 - u) + logf(k[i + 1].width) * u);
}

void updateScreen(Obj& o, float t) {
    if (o.clips.empty()) return;
    int seg = 0; for (size_t i = 0; i < o.clips.size(); i++) if (t >= o.clips[i].at) seg = (int)i;
    auto& c = o.clips[seg]; float lt = max(0.f, min(t - c.at, c.dur));
    long idx = lroundf((c.in + lt) * 60.f);
    if (seg == o.liveSeg && idx == o.liveIdx && o.live) return;
    Reader& r = *o.readers[seg]; r.get(idx);
    auto tx = make_shared<Tex>(); tx->init(r.dw, r.dh, 3); tx->m[0] = r.cur; tx->mips();
    int L = tx->levels() - 1; for (int c3 = 0; c3 < 3; c3++) o.avg[c3] = tx->m[L][c3] / 255.f;
    o.live = tx; o.liveSeg = seg; o.liveIdx = idx;
}

shared_ptr<Tex> textTex(Obj& o, float& hw, float& hh, float scale) {
    Font& F = getFont(o.font); float res = 420.f, px = o.em * res;
    int asc, desc, gap; stbtt_GetFontVMetrics(&F.f, &asc, &desc, &gap); float sc = stbtt_ScaleForMappingEmToPixels(&F.f, px);
    float tw = textWidth(F, o.text, px, o.track), pad = px * .12f; int W = (int)ceilf(tw + 2 * pad), H = (int)ceilf((asc - desc) * sc + 2 * pad);
    Bmp b(W, H); drawText(b, F, o.text, pad, pad + asc * sc, px, o.track, V(1.f));
    hw = W / res * .5f; hh = H / res * .5f; (void)scale; return bmpTex(b);
}
// Nexus splash mark: the five-row OpenMono glyph block from nexus-tui paint::LOGO.
// Rendered as animated alpha cards: particles assemble the glyph cells, a light sweeps left to
// right group by group (`_/` pairs), each lit group gets a tight glyph-shaped glow, then a flash.
struct LogoCell { int row, col, type, group; };
struct LogoGroup { vector<pair<int,int>> cells; int col; };
struct LogoGlyph { int w = 0, h = 0; vector<float> a, blur; };
static void boxBlur(const vector<float>& src, vector<float>& dst, int w, int h, int r) {
    vector<float> tmp(src.size(), 0.f); dst.resize(src.size());
    for (int y = 0; y < h; y++) for (int x = 0; x < w; x++) {
        float s = 0; for (int k = -r; k <= r; k++) s += src[(size_t)y * w + max(0, min(x + k, w - 1))];
        tmp[(size_t)y * w + x] = s / (2 * r + 1);
    }
    for (int y = 0; y < h; y++) for (int x = 0; x < w; x++) {
        float s = 0; for (int k = -r; k <= r; k++) s += tmp[(size_t)max(0, min(y + k, h - 1)) * w + x];
        dst[(size_t)y * w + x] = s / (2 * r + 1);
    }
}
struct LogoAssets {
    static constexpr int W = 900, H = 700;
    float cellW = 0, lineH = 0, gridLeft = 0, gridTop = 0; int gx[14] = {}, gy[5] = {};
    LogoGlyph gl[2]; vector<LogoCell> cells; vector<LogoGroup> groups; bool built = false;
    void build() {
        static const char* rows[5] = {
            "    _/      _/",
            "   _/_/    _/",
            "  _/  _/  _/",
            " _/    _/_/",
            "_/      _/",
        };
        Font& F = getFont("OpenMono-Bold");
        float fontPx = 72.f; int asc, desc, gap; stbtt_GetFontVMetrics(&F.f, &asc, &desc, &gap);
        float sc = stbtt_ScaleForMappingEmToPixels(&F.f, fontPx);
        int adv, lsb; stbtt_GetCodepointHMetrics(&F.f, '_', &adv, &lsb); cellW = adv * sc;
        lineH = max(fontPx * 4.f / 3.f, (asc - desc) * sc + 4.f);
        gridLeft = (W - 14 * cellW) * .5f; gridTop = (H - 5 * lineH) * .5f;
        for (int c = 0; c < 14; c++) gx[c] = (int)lroundf(gridLeft + c * cellW);
        for (int r = 0; r < 5; r++) gy[r] = (int)lroundf(gridTop + r * lineH);
        int gw = (int)ceilf(cellW) + 6, gh = (int)ceilf(lineH) + 6;
        for (int t = 0; t < 2; t++) {
            const char* ch = t == 0 ? "_" : "/";
            Bmp b(gw, gh); float base = 3.f + (lineH - (asc - desc) * sc) * .5f + asc * sc;
            drawText(b, F, ch, 3.f, base, fontPx, 0.f, V(1.f));
            LogoGlyph& G = gl[t]; G.w = gw; G.h = gh; G.a.resize((size_t)gw * gh);
            for (size_t i = 0; i < G.a.size(); i++) G.a[i] = b.p[i * 4 + 3];
            vector<float> tmp; boxBlur(G.a, tmp, gw, gh, 3); boxBlur(tmp, G.blur, gw, gh, 3);
        }
        struct Raw { int col, r0, c0, r1, c1; }; vector<Raw> raw;
        for (int r = 0; r < 5; r++) {
            int len = (int)strlen(rows[r]);
            for (int c = 0; c + 1 < len; c++)
                if (rows[r][c] == '_' && rows[r][c + 1] == '/') { raw.push_back({c, r, c, r, c + 1}); c++; }
        }
        sort(raw.begin(), raw.end(), [](const Raw& a, const Raw& b) { return a.col < b.col; });
        for (size_t gi = 0; gi < raw.size(); gi++) {
            LogoGroup G; G.col = raw[gi].col; G.cells.push_back({raw[gi].r0, raw[gi].c0}); G.cells.push_back({raw[gi].r1, raw[gi].c1});
            groups.push_back(G);
            cells.push_back({raw[gi].r0, raw[gi].c0, 0, (int)gi});
            cells.push_back({raw[gi].r1, raw[gi].c1, 1, (int)gi});
        }
        built = true;
    }
};
shared_ptr<Tex> logoAnimTex(Obj& o, float t) {
    static LogoAssets A; if (!A.built) A.build();
    int W = A.W, H = A.H; size_t N = (size_t)W * H;
    vector<float> rgb(N, 0.f), alpha(N, 0.f), glow(N, 0.f), part(N, 0.f);
    float age = o.hasAnim ? t - o.animT0 : 1e6f;
    float assemble = (o.hasAnim && o.animAssemble > 1e-4f) ? clamp1(age / o.animAssemble) : 1.f;
    float flash = 0.f;
    if (o.hasAnim && o.animFlashT0 >= 0 && o.animFlashDur > 1e-4f && age >= o.animFlashT0 && age <= o.animFlashT0 + o.animFlashDur) {
        float k = (age - o.animFlashT0) / o.animFlashDur; flash = max(flash, 1.f - fabsf(2 * k - 1));
    }
    if (o.hasAnim && o.animFlash2T0 >= 0 && o.animFlash2Dur > 1e-4f && age >= o.animFlash2T0 && age <= o.animFlash2T0 + o.animFlash2Dur) {
        float k = (age - o.animFlash2T0) / o.animFlash2Dur; flash = max(flash, 1.f - fabsf(2 * k - 1));
    }
    int ng = (int)A.groups.size(); vector<float> gp(ng, 0.f);
    if (o.hasAnim && o.animSweepDur > 1e-4f && ng > 0) for (int g = 0; g < ng; g++) {
        float gt = o.animSweepT0 + o.animSweepDur * (ng > 1 ? (float)g / (ng - 1) : 0.f);
        float u = (age - gt) / .11f; if (fabsf(u) < 3.f) gp[g] = expf(-u * u);
    }
    float baseCol = 1.f;
    if (o.hasAnim) {
        if (o.animFlashT0 >= 0) baseCol = age > o.animFlashT0 + o.animFlashDur ? .95f : .64f;
        else baseCol = age > o.animSweepT0 + o.animSweepDur ? .95f : .74f;
    }
    for (size_t ci = 0; ci < A.cells.size(); ci++) {
        const LogoCell& c = A.cells[ci];
        float delay = rnd(hash32((uint32_t)ci * 7919u + 313u)) * .6f;
        float k = assemble >= .999f ? 1.f : clamp1((assemble - delay) / .4f);
        float e = 1.f - powf(1.f - k, 3.f), vis = k * k;
        float lit = max(gp[c.group], flash);
        float col = baseCol + (1.f - baseCol) * lit;
        LogoGlyph& G = A.gl[c.type];
        int ox = A.gx[c.col] - 3, oy = A.gy[c.row] - 3;
        int y0 = max(0, -oy), y1 = min(G.h, H - oy), x0 = max(0, -ox), x1 = min(G.w, W - ox);
        if (vis > .002f) {
            float gamt = (gp[c.group] * .95f + flash * 3.2f) * vis;
            for (int y = y0; y < y1; y++) for (int x = x0; x < x1; x++) {
                int px = ox + x, py = oy + y; size_t di = (size_t)py * W + px;
                float m = G.a[(size_t)y * G.w + x];
                if (m > .002f) { float cov = m * vis; if (cov > alpha[di]) alpha[di] = cov; float cc = col * cov; if (cc > rgb[di]) rgb[di] = cc; }
                if (gamt > .002f) { float gb = G.blur[(size_t)y * G.w + x]; if (gb > 0) glow[di] += gb * gamt * 1.5f; }
            }
        }
        if (assemble < .999f) {
            uint32_t h = hash32((uint32_t)ci * 2654435761u + 17u);
            float sx = rnd(h) * W, sy = rnd(h ^ 0x9e3779b9u) * H;
            float tx = A.gx[c.col] + A.cellW * .5f, ty = A.gy[c.row] + A.lineH * .5f;
            float px = sx + (tx - sx) * e, py = sy + (ty - sy) * e;
            float fade = 1.f - clamp1((k - .72f) / .28f); fade *= fade;
            if (fade > .002f) {
                float rad = 4.2f; int bx0 = max(0, (int)floorf(px - rad)), bx1 = min(W, (int)ceilf(px + rad) + 1), by0 = max(0, (int)floorf(py - rad)), by1 = min(H, (int)ceilf(py + rad) + 1);
                for (int yy = by0; yy < by1; yy++) for (int xx = bx0; xx < bx1; xx++) {
                    float d = len(V(xx + .5f - px, yy + .5f - py, 0)); float cov = clamp1(1.f - d / rad);
                    if (cov > 0) part[(size_t)yy * W + xx] += cov * cov * fade * .9f;
                }
            }
        }
    }
    Bmp b(W, H);
    for (size_t i = 0; i < N; i++) {
        float v = clamp1(rgb[i] + glow[i] + part[i]); float a = clamp1(alpha[i]);
        b.p[i * 4] = v; b.p[i * 4 + 1] = v; b.p[i * 4 + 2] = v; b.p[i * 4 + 3] = a;
    }
    return bmpTex(b);
}
shared_ptr<Tex> nodeTex(Obj& o, float& hw, float& hh) {
    float res = 300.f; int W = (int)(o.size.x * res), H = (int)(o.size.y * res); Bmp b(W, H); float r = H * .5f;
    for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) {
        float qx = fabsf(x + .5f - W * .5f) - (W * .5f - r), qy = y + .5f - H * .5f; float d = len(V(max(qx, 0.f), qy, 0)) - r;
        float fill = clamp1(.5f - d), edge = clamp1(.5f - fabsf(d + 1.5f) / 1.5f) * 1.0f; float* q = &b.p[((size_t)y * W + x) * 4];
        V c = S.nodeFill * fill; c = mixv(c, S.accent, edge * .85f); q[0] = c.x; q[1] = c.y; q[2] = c.z; q[3] = max(fill, edge);
    }
    Font& F = getFont("OpenMono-Medium"); float px = H * .32f, tw = textWidth(F, o.text, px, o.track), x0 = (W - tw) * .5f + H * .12f;
    int asc, desc, gap; stbtt_GetFontVMetrics(&F.f, &asc, &desc, &gap); float sc = stbtt_ScaleForMappingEmToPixels(&F.f, px);
    drawText(b, F, o.text, x0, H * .5f + (asc + desc) * sc * .5f, px, o.track, S.accent);
    float dr = H * .06f, dx = x0 - H * .26f, dy = H * .5f;
    for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) { float d = len(V(x + .5f - dx, y + .5f - dy, 0)) - dr; float a = clamp1(.5f - d); if (a > 0) { float* q = &b.p[((size_t)y * W + x) * 4];
        q[0] = S.success.x * a + q[0] * (1 - a); q[1] = S.success.y * a + q[1] * (1 - a); q[2] = S.success.z * a + q[2] * (1 - a); q[3] = a + q[3] * (1 - a); } }
    hw = o.size.x * .5f; hh = o.size.y * .5f; return bmpTex(b);
}

void buildFrame(Ctx& C, float t) {
    C.boxes.clear(); C.cards.clear();
    for (auto& op : scene.objs) {
        Obj& o = *op; float a = o.a.f(t, 1.f);
        if (o.backdrop && S.backdropA < 1.f) a *= 1.f + (S.backdropA - 1.f) * (1.f - smooth((a - .35f) / .65f));
        if (a <= .002f) continue;
        Pose P = poseOf(o, t);
        if (o.type == "screen") {
            updateScreen(o, t); if (!o.live) continue;
            float W = o.size.x * P.s, H = o.size.y * P.s, bz = o.bez * P.s;
            Box b; b.c = P.c; for (int i = 0; i < 3; i++) b.ax[i] = P.ax[i]; b.h = V(W * .5f + bz, H * .5f + bz, o.thick * .5f * P.s); b.kind = 1; b.tex = o.live.get(); b.bez = bz;
            b.rad = o.rad * P.s; b.a = a; b.inW = W * .5f; b.inH = H * .5f; b.glow = 0; b.avg = V(o.avg[0], o.avg[1], o.avg[2]); C.boxes.push_back(b);
        } else if (o.type == "logo") {
            o.tex = logoAnimTex(o, t);
            float fs = o.em * .12f * P.s, cw = 12.6f * fs, ch = 9.8f * fs;
            Card c; c.c = P.c; c.u = P.ax[0]; c.v = P.ax[1]; c.n = P.ax[2]; c.hw = cw * .5f; c.hh = ch * .5f; c.tex = o.tex.get(); c.a = a; c.glow = o.glow;
            c.tint = V(1.f); C.cards.push_back(c);
        } else if (o.type == "text" || o.type == "node") {
            if (o.type == "text" && o.typeT0 >= 0) {
                int n = max(0, min((int)o.full.size(), (int)((t - o.typeT0) * o.cps)));
                if (n == 0) continue;
                if (n != o.typeN) { o.typeN = n; o.text = o.full.substr(0, n); o.tex.reset(); }
            }
            if (!o.tex) { float hw, hh; o.tex = o.type == "text" ? textTex(o, hw, hh, 1) : nodeTex(o, hw, hh); o.size = V(hw * 2, hh * 2, 0); }
            Card c; float hw = o.size.x * .5f * P.s, hh = o.size.y * .5f * P.s; V off = o.type == "text" ? P.ax[0] * (o.align == "l" ? hw : o.align == "r" ? -hw : 0.f) : V(0.f);
            c.c = P.c + off; c.u = P.ax[0]; c.v = P.ax[1]; c.n = P.ax[2]; c.hw = hw; c.hh = hh; c.tex = o.tex.get(); c.a = a; c.glow = o.glow;
            c.tint = o.type == "text" ? S.named(S.lightBg > 0 && !o.colorLight.empty() ? o.colorLight : o.color, V(1.f)) : V(1.f); C.cards.push_back(c);
        } else if (o.type == "line") {
            auto pv = o.pts.eval(t); float dr = o.draw.f(t, 1.f); size_t n = pv.size() / 3; if (n < 2) continue;
            float total = 0; for (size_t i = 1; i < n; i++) total += len(V(pv[i * 3], pv[i * 3 + 1], pv[i * 3 + 2]) - V(pv[i * 3 - 3], pv[i * 3 - 2], pv[i * 3 - 1]));
            float run = 0, lim = total * dr;
            for (size_t i = 1; i < n && run < lim; i++) {
                V p0(pv[i * 3 - 3], pv[i * 3 - 2], pv[i * 3 - 1]), p1(pv[i * 3], pv[i * 3 + 1], pv[i * 3 + 2]); float L = len(p1 - p0); if (L < 1e-5f) continue;
                float f = min(1.f, (lim - run) / L); p1 = mixv(p0, p1, f); run += L; V d = unit(p1 - p0), mid = (p0 + p1) * .5f;
                V u = fabsf(d.z) > .9f ? V(1, 0, 0) : unit(cross(d, V(0, 0, 1))); V w = cross(d, u);
                Box b; b.c = mid; b.ax[0] = d; b.ax[1] = u; b.ax[2] = unit(w); float hw = o.width * .5f; b.h = V(len(p1 - p0) * .5f + hw, hw, hw);
                b.kind = 2; b.tex = nullptr; b.a = a; b.emit = S.named(o.color, S.lineCol); b.glow = o.glow > 0 ? o.glow : .6f; b.bez = b.rad = b.inW = b.inH = 0; b.avg = V(0.f); C.boxes.push_back(b);
            }
        }
    }
}

// ---------------------------------------------------------------- captions
string captionStyle = "kinetic";
struct CapWord { string text; bool bold; float x, tw; int w, h, pad; shared_ptr<Tex> tex; };
struct CapLayout { vector<CapWord> words; vector<float> charX; string plain; float width = 0, px = 0, lineH = 0; int Ht = 0, pad = 0; };
map<long long, CapLayout> capLayouts;

shared_ptr<Tex> capWordTex(const string& text, bool bold, float px, float track, int Ht, int pad, float asc, int Wd, float tw) {
    Font& F = getFont(bold ? "OpenMono-Bold" : "OpenMono-Medium");
    float sc = stbtt_ScaleForMappingEmToPixels(&F.f, px);
    Bmp b(Wd, Ht);
    drawText(b, F, text, (float)pad, pad + asc * sc, px, track, V(1.f));
    vector<float> mask((size_t)Wd * Ht, 0.f);
    for (size_t i = 0; i < mask.size(); i++) mask[i] = b.p[i * 4 + 3];
    int r = max(1, (int)lroundf(px * .055f)); vector<float> tmp(mask.size(), 0.f), blur(mask.size(), 0.f);
    for (int y = 0; y < Ht; y++) for (int x = 0; x < Wd; x++) {
        float s = 0; for (int k = -r; k <= r; k++) s += mask[(size_t)y * Wd + max(0, min(x + k, Wd - 1))];
        tmp[(size_t)y * Wd + x] = s / (2 * r + 1);
    }
    for (int y = 0; y < Ht; y++) for (int x = 0; x < Wd; x++) {
        float s = 0; for (int k = -r; k <= r; k++) s += tmp[(size_t)max(0, min(y + k, Ht - 1)) * Wd + x];
        blur[(size_t)y * Wd + x] = s / (2 * r + 1);
    }
    int dy = max(1, (int)lroundf(px * .055f));
    Bmp outb(Wd, Ht);
    for (int y = 0; y < Ht; y++) for (int x = 0; x < Wd; x++) {
        float s = y - dy >= 0 ? blur[(size_t)(y - dy) * Wd + x] : 0.f;
        float* q = &outb.p[((size_t)y * Wd + x) * 4]; q[0] = q[1] = q[2] = 0; q[3] = clamp1(s * .85f);
    }
    drawText(outb, F, text, (float)pad, pad + asc * sc, px, track, bold ? V(1.f) : V(.94f));
    return bmpTex(outb);
}

CapLayout& capLayout(int i, int W, float px) {
    long long key = ((long long)i << 20) | (long long)lroundf(px * 10.f);
    auto it = capLayouts.find(key); if (it != capLayouts.end()) return it->second;
    CapLayout L; L.px = px; float track = .015f;
    vector<char> chars; vector<bool> bolds; bool em = false;
    for (char c : caps[i].text) { if (c == '*') { em = !em; continue; } chars.push_back(c); bolds.push_back(em); }
    L.plain.assign(chars.begin(), chars.end());
    Font& Fn = getFont("OpenMono-Medium"), &Fb = getFont("OpenMono-Bold");
    int asc, desc, gap; stbtt_GetFontVMetrics(&Fn.f, &asc, &desc, &gap);
    float sc = stbtt_ScaleForMappingEmToPixels(&Fn.f, L.px);
    L.lineH = (asc - desc) * sc; int pad = (int)ceilf(L.px * .5f); L.pad = pad; L.Ht = (int)ceilf(L.lineH) + 2 * pad;
    L.charX.clear(); L.charX.push_back(0.f);
    float x = 0; size_t k = 0;
    while (k < chars.size()) {
        if (chars[k] == ' ') {
            int adv, lsb; stbtt_GetCodepointHMetrics(&Fn.f, ' ', &adv, &lsb); x += adv * stbtt_ScaleForMappingEmToPixels(&Fn.f, L.px) + track * L.px;
            L.charX.push_back(x); k++; continue;
        }
        size_t j = k; while (j < chars.size() && chars[j] != ' ') j++;
        string word(chars.begin() + k, chars.begin() + j); bool bold = bolds[k];
        Font& F = bold ? Fb : Fn; float fsc = stbtt_ScaleForMappingEmToPixels(&F.f, L.px);
        CapWord w; w.text = word; w.bold = bold; w.x = x; w.tw = textWidth(F, word, L.px, track);
        w.pad = pad; w.w = (int)ceilf(w.tw) + 2 * pad; w.h = L.Ht;
        w.tex = capWordTex(word, bold, L.px, track, L.Ht, pad, asc, w.w, w.tw);
        L.words.push_back(w);
        for (size_t c = k; c < j; c++) {
            int adv, lsb; stbtt_GetCodepointHMetrics(&F.f, (unsigned char)chars[c], &adv, &lsb);
            x += adv * fsc + track * L.px; L.charX.push_back(x);
        }
        k = j;
    }
    L.width = x; return capLayouts[key] = L;
}

void drawCapWord(uint8_t* out, int W, int H, const CapWord& word, float cx, float cy, float scale, float alpha, float clipX) {
    if (alpha <= 0.002f) return;
    float ow = word.w * scale, oh = word.h * scale;
    float ox = cx - ow * .5f, oy = cy - oh * .5f;
    int x0 = max(0, (int)floorf(ox)), x1 = min(W, (int)ceilf(ox + ow)), y0 = max(0, (int)floorf(oy)), y1 = min(H, (int)ceilf(oy + oh));
    for (int y = y0; y < y1; y++) for (int x = x0; x < x1; x++) {
        if (clipX > -1e9f && x + .5f > clipX) continue;
        float u = (x + .5f - ox) / ow, v = (y + .5f - oy) / oh; if (u < 0 || u >= 1 || v < 0 || v >= 1) continue;
        float o[4]; word.tex->bilinear(0, u, v, o);
        if (o[3] <= 0.002f) continue;
        float a = clamp1(o[3] * alpha); size_t i = ((size_t)y * W + x) * 3;
        for (int c = 0; c < 3; c++) {
            float v0 = out[i + c] / 255.f;
            v0 = v0 * (1 - a) + clamp1(o[c] * alpha);
            out[i + c] = (uint8_t)(clamp1(v0) * 255.f + .5f);
        }
    }
}

void drawCaptions(uint8_t* out, int W, int H, float t) {
    float sc = W / 1920.f; float maxEnv = 0;
    for (size_t ci = 0; ci < caps.size(); ci++) {
        if (caps[ci].style == "composer") continue;
        float lt = t - caps[ci].t; if (lt < 0 || lt > caps[ci].dur) continue;
        float fadeOut = 1 - ez(3, (lt - (caps[ci].dur - .22f)) / .22f);
        if (fadeOut > 0) maxEnv = max(maxEnv, fadeOut * clamp1(lt / .22f));
    }
    if (maxEnv > 0.002f) {
        int sy = (int)(H * .80f); float strength = .66f * maxEnv;
        for (int y = sy; y < H; y++) {
            float g = (float)(y - sy) / max(1, H - sy); g = g * g * (3 - 2 * g); float k = 1 - strength * g;
            for (int x = 0; x < W; x++) for (int c = 0; c < 3; c++) out[((size_t)y * W + x) * 3 + c] = (uint8_t)(out[((size_t)y * W + x) * 3 + c] * k + .5f);
        }
    }
    for (size_t ci = 0; ci < caps.size(); ci++) {
        float lt = t - caps[ci].t; if (lt < 0 || lt > caps[ci].dur) continue;
        if (caps[ci].style == "composer") {
            float px = W * 58.f / 1920.f;
            CapLayout& L = capLayout((int)ci, W, px);
            float td = caps[ci].typeDur > .02f ? min(caps[ci].typeDur, caps[ci].dur) : min(caps[ci].dur, 1.2f);
            int n = (int)floorf(clamp1(lt / td) * (float)L.plain.size() + 1e-4f);
            n = max(0, min(n, (int)L.plain.size()));
            float cutX = L.charX[min(n, (int)L.charX.size() - 1)];
            float lineCy = H * (caps[ci].y > 0 ? caps[ci].y : .50f), lineLeft = W * .5f - L.width * .5f;
            for (auto& w : L.words) drawCapWord(out, W, H, w, lineLeft + w.x - w.pad + w.w * .5f, lineCy, 1.f, 1.f, lineLeft + cutX);
            if (fmodf(lt + .265f, .53f) < .27f) {
                int x0 = max(0, (int)floorf(lineLeft + cutX + px * .10f)), x1 = min(W, x0 + max(2, (int)(px * .42f)));
                int y0 = max(0, (int)floorf(lineCy - L.lineH * .42f)), y1 = min(H, (int)ceilf(lineCy + L.lineH * .44f));
                for (int y = y0; y < y1; y++) for (int x = x0; x < x1; x++) {
                    size_t i = ((size_t)y * W + x) * 3;
                    for (int c = 0; c < 3; c++) out[i + c] = (uint8_t)(clamp1(out[i + c] / 255.f * .06f + .94f) * 255.f + .5f);
                }
            }
            continue;
        }
        float fadeOut = 1 - ez(3, (lt - (caps[ci].dur - .22f)) / .22f); if (fadeOut <= 0.002f) continue;
        CapLayout& L = capLayout((int)ci, W, W * 44.f / 1920.f);
        float lineTop = H - 64.f * sc - L.lineH, lineLeft = W * .5f - L.width * .5f, lineCy = lineTop + L.lineH * .5f;
        if (captionStyle == "typed") {
            int n = min((int)L.plain.size(), (int)floorf(max(0.f, lt - .04f) * 40.f));
            float cutX = lineLeft + L.charX[min(n, (int)L.charX.size() - 1)];
            for (auto& w : L.words) drawCapWord(out, W, H, w, lineLeft + w.x - w.pad + w.w * .5f, lineCy, 1.f, fadeOut, cutX);
            if (n < (int)L.plain.size()) {
                int x0 = max(0, (int)floorf(cutX)), x1 = min(W, x0 + max(2, (int)(L.px * .42f)));
                int y0 = max(0, (int)floorf(lineTop + L.lineH * .04f)), y1 = min(H, (int)ceilf(lineTop + L.lineH * .96f));
                float bl = fadeOut * (.55f + .35f * sq(sinf(lt * 12.f)));
                for (int y = y0; y < y1; y++) for (int x = x0; x < x1; x++) {
                    size_t i = ((size_t)y * W + x) * 3; for (int c = 0; c < 3; c++) out[i + c] = (uint8_t)(clamp1(out[i + c] / 255.f * (1 - bl) + bl) * 255.f + .5f);
                }
            }
        } else if (captionStyle == "reveal") {
            float p = ez(2, clamp1(lt / .52f)), slide = (1 - p) * 12.f * sc;
            float cutX = lineLeft + slide + p * (L.width + 4 * sc);
            for (auto& w : L.words) drawCapWord(out, W, H, w, lineLeft + slide + w.x - w.pad + w.w * .5f, lineCy, 1.f, fadeOut, cutX);
        } else {
            for (size_t wi = 0; wi < L.words.size(); wi++) {
                auto& w = L.words[wi]; float p = ez(2, clamp1((lt - wi * .055f) / .26f)); if (p <= 0) continue;
                float yOff = (1 - p) * 16.f * sc;
                drawCapWord(out, W, H, w, lineLeft + w.x - w.pad + w.w * .5f, lineCy + yOff, .96f + .04f * p, p * fadeOut, -1e9f);
            }
        }
    }
}

// ---------------------------------------------------------------- main render
int main(int argc, char** argv) {
    if (argc < 6) { fprintf(stderr, "usage: render <film dir> <style id> <scene> <from s> <to s> [spp] [w h]\n"); return 2; }
    filmDir = argv[1]; string styleId = argv[2], sceneId = argv[3]; float from = atof(argv[4]), to = atof(argv[5]);
    int spp = argc > 6 ? atoi(argv[6]) : 8, W = argc > 8 ? atoi(argv[7]) : 1920, H = argc > 8 ? atoi(argv[8]) : 1080;
    TL = loadJson(filmDir + "/timeline.json"); J styles = loadJson(filmDir + "/styles.json");
    if (!styles.has(styleId)) { fprintf(stderr, "no style %s\n", styleId.c_str()); return 2; }
    S.load(styles[styleId]); const char* fe = getenv("NEXUS_FONTS"); fontDir = fe ? fe : filmDir + "/" + TL["fonts"].str("fonts");
    loadScene(sceneId);
    bool sceneHasAmbient = false;
    for (auto& op : scene.objs) if (op->type == "ambient") sceneHasAmbient = true;
    for (auto& op : scene.objs) if (op->type == "flat") for (auto& r : op->readers) r->setTarget(W, H);
    const char* cse = getenv("NEXUS_CAPTION_STYLE"); captionStyle = cse ? cse : TL["captionStyle"].str("kinetic");
    if (scene.bloom >= 0) S.bloom = scene.bloom;
    if (scene.grain >= 0) S.grain = scene.grain;
    if (scene.halo >= 0) S.halo = scene.halo;
    float apertureBase = scene.aperture >= 0 ? scene.aperture : (float)TL["aperture"].num(.1);
    if (getenv("DBG")) for (auto& k : scene.cam) fprintf(stderr, "cam t=%.2f eye %.2f %.2f %.2f look %.2f %.2f %.2f w %.2f\n", k.t, k.eye.x, k.eye.y, k.eye.z, k.look.x, k.look.y, k.look.z, k.width);
    for (auto& c : TL["captions"].a) { float gt = (float)c["t"].num() - scene.start; if (gt > -5 && gt < scene.dur) caps.push_back({gt, (float)c["dur"].num(), c["text"].str(), c["style"].str(), (float)c["typeDur"].num(0), (float)c["y"].num(-1)}); }
    int f0 = (int)lround(from * 60), f1 = (int)lround(to * 60); unsigned nth = getenv("THREADS") ? (unsigned)atoi(getenv("THREADS")) : max(1u, thread::hardware_concurrency());
    vector<float> frame((size_t)W * H * 3), glow((size_t)W * H * 3); vector<uint8_t> out((size_t)W * H * 3);
    auto t0 = chrono::steady_clock::now();
    int step = getenv("STEP") ? atoi(getenv("STEP")) : 1;
    struct FlatFrame { const uint8_t* px; float a; bool mono; };
    vector<uint8_t> keepColor;
    for (int f = f0; f < f1; f += step) {
        float t = f / 60.f;
        vector<FlatFrame> flats;
        for (auto& op : scene.objs) if (op->type == "flat" && !op->clips.empty()) {
            float fa = op->a.f(t, 1.f); if (fa <= .002f) continue;
            int seg = 0; for (size_t i = 0; i < op->clips.size(); i++) if (t >= op->clips[i].at) seg = (int)i;
            auto& c = op->clips[seg]; float lt = max(0.f, min(t - c.at, c.dur)); long idx = lroundf((c.in + lt) * 60.f);
            Reader& r = *op->readers[seg]; r.get(idx);
            if (r.cur.size() == out.size()) flats.push_back({r.cur.data(), min(1.f, fa), op->mono});
        }
        keepColor.clear();
        Ctx C; C.W = W; C.H = H; C.spp = spp; C.T = t + scene.start; buildFrame(C, t); buildGobo(C.T);
        if (getenv("DBG")) for (auto& b : C.boxes) fprintf(stderr, "box kind %d c %.2f %.2f %.2f h %.2f %.2f %.2f a %.2f\n", b.kind, b.c.x, b.c.y, b.c.z, b.h.x, b.h.y, b.h.z, b.a);
        V look; float fw; camAt(t, C.eye, look, fw); C.fwd = unit(look - C.eye); C.right = unit(cross(C.fwd, V(0, 1, 0))); C.up = cross(C.right, C.fwd);
        float dist = len(look - C.eye); C.focal = dist / fw; C.pixAng = 1.f / (W * C.focal); float aperture = apertureBase * min(dist / 4.9f, 1.f) * S.apertureK;
        atomic<int> nextRow{0};
        auto work = [&]() {
            for (int y; (y = nextRow++) < H;) for (int x = 0; x < W; x++) {
                uint32_t hs = hash32(x * 9781u + y * 6271u + 17u); float ox = rnd(hs), oy = rnd(hs ^ 0x55555u), rot = rnd(hs ^ 0xabcdefu) * 6.2831853f; V acc, g;
                for (int s = 0; s < spp; s++) {
                    float px = fmodf(.5f + s * .7548776662f + ox, 1.f), py = fmodf(.5f + s * .5698402909f + oy, 1.f);
                    V dir = C.fwd + (C.right * (x + px - .5f * W) + C.up * (.5f * H - (y + py))) * (1.f / (W * C.focal));
                    float rr = sqrtf((s + .5f) / spp) * aperture, th = s * 2.39996f + rot;
                    V eye = C.eye + C.right * (rr * cosf(th)) + C.up * (rr * sinf(th)), Pf = C.eye + dir * (dist / dot(dir, C.fwd)), rd = unit(Pf - eye);
                    V c = trace(C, eye, rd, 0, C.pixAng / sqrtf((float)spp) * .9f, 0, &g, nullptr);
                    acc += V(min(c.x, 1.5f), min(c.y, 1.5f), min(c.z, 1.5f));
                }
                acc = acc * (1.f / spp); g = g * (1.f / spp); size_t i = ((size_t)y * W + x) * 3;
                frame[i] = acc.x; frame[i + 1] = acc.y; frame[i + 2] = acc.z; glow[i] = g.x; glow[i + 1] = g.y; glow[i + 2] = g.z;
            }
        };
        vector<thread> th; for (unsigned i = 0; i < nth; i++) th.emplace_back(work); for (auto& x : th) x.join();
        // bloom: two blurred, down-sampled copies of the glow layer
        if (S.bloom > 0) {
            for (int lvl = 0; lvl < 2; lvl++) {
                int D = lvl == 0 ? 4 : 16, w = W / D, h = H / D; vector<float> a((size_t)w * h * 3, 0.f), b(a.size());
                for (int y = 0; y < h * D; y++) for (int x = 0; x < w * D; x++) for (int c = 0; c < 3; c++) a[((size_t)(y / D) * w + x / D) * 3 + c] += glow[((size_t)y * W + x) * 3 + c] / (D * D);
                int r = lvl == 0 ? 6 : 5;
                for (int pass = 0; pass < 2; pass++) {
                    for (int y = 0; y < h; y++) for (int c = 0; c < 3; c++) { float s = 0; for (int x = -r; x <= r; x++) s += a[((size_t)y * w + max(0, min(x, w - 1))) * 3 + c];
                        for (int x = 0; x < w; x++) { b[((size_t)y * w + x) * 3 + c] = s / (2 * r + 1); s += a[((size_t)y * w + min(w - 1, x + r + 1)) * 3 + c] - a[((size_t)y * w + max(0, x - r)) * 3 + c]; } }
                    for (int x = 0; x < w; x++) for (int c = 0; c < 3; c++) { float s = 0; for (int y = -r; y <= r; y++) s += b[((size_t)max(0, min(y, h - 1)) * w + x) * 3 + c];
                        for (int y = 0; y < h; y++) { a[((size_t)y * w + x) * 3 + c] = s / (2 * r + 1); s += b[((size_t)min(h - 1, y + r + 1) * w + x) * 3 + c] - b[((size_t)max(0, y - r) * w + x) * 3 + c]; } }
                }
                float k = S.bloom * (lvl == 0 ? .9f : 1.1f);
                for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) {
                    float fx = clamp1((x + .5f) / D - .5f > 0 ? ((x + .5f) / D - .5f) / max(1, w - 1) : 0) * (w - 1), fy = clamp1((y + .5f) / D - .5f > 0 ? ((y + .5f) / D - .5f) / max(1, h - 1) : 0) * (h - 1);
                    int ix = min((int)fx, w - 1), iy = min((int)fy, h - 1), jx = min(ix + 1, w - 1), jy = min(iy + 1, h - 1); float ax = fx - ix, ay = fy - iy;
                    for (int c = 0; c < 3; c++) {
                        float v = (a[((size_t)iy * w + ix) * 3 + c] * (1 - ax) + a[((size_t)iy * w + jx) * 3 + c] * ax) * (1 - ay) + (a[((size_t)jy * w + ix) * 3 + c] * (1 - ax) + a[((size_t)jy * w + jx) * 3 + c] * ax) * ay;
                        frame[((size_t)y * W + x) * 3 + c] += v * k;
                    }
                }
            }
        }
        if (sceneHasAmbient) {
            float ambA = 1.f;
            if (ambA > .002f) {
                float sc = W / 1920.f; int count = min(96, max(24, (int)((W / (9 * sc)) * (H / (20 * sc)) / 48)));
                for (int i = 0; i < count; i++) {
                    uint32_t h = hash32((uint32_t)i * 2654435761u + 1000u);
                    int vx = (int)((h >> 3) % 7) - 3; if (vx == 0) vx = 1;
                    int vy = (int)((h >> 8) % 5) - 2;
                    float x0 = rnd(h) * W, y0 = rnd(h ^ 0x55aa55aau) * H;
                    float x = fmodf(x0 + t * vx * 24.f * sc, (float)W); if (x < 0) x += W;
                    float y = fmodf(y0 + t * vy * 12.f * sc, (float)H); if (y < 0) y += H;
                    float ph = fmodf(t / 1.5f + (float)(h % 3) / 3.f, 1.f);
                    float lift = ph < 1.f / 3.f ? max(0.f, sinf(PI * ph * 3.f)) : 0.f;
                    float al = (.15f + .28f * lift) * ambA, rad = 2.4f * sc;
                    int bx0 = max(0, (int)floorf(x - rad)), bx1 = min(W, (int)ceilf(x + rad) + 1);
                    int by0 = max(0, (int)floorf(y - rad)), by1 = min(H, (int)ceilf(y + rad) + 1);
                    for (int yy = by0; yy < by1; yy++) for (int xx = bx0; xx < bx1; xx++) {
                        float d = len(V(xx + .5f - x, yy + .5f - y, 0)); float cov = clamp1(1.f - d / rad); if (cov <= 0) continue;
                        size_t di = ((size_t)yy * W + xx) * 3; float lum = (frame[di] + frame[di + 1] + frame[di + 2]) / 3.f;
                        if (lum < .12f) { float v = al * cov * cov; frame[di] += v; frame[di + 1] += v; frame[di + 2] += v; }
                    }
                }
            }
        }
        for (int y = 0; y < H; y++) for (int x = 0; x < W; x++) for (int c = 0; c < 3; c++) {
            if (S.vig > 0) { float rx = (x + .5f) / W - .5f, ry = (y + .5f) / H - .5f; frame[((size_t)y * W + x) * 3 + c] *= 1 - S.vig * (rx * rx + ry * ry) * 2.2f; }
            if (S.grain > 0) frame[((size_t)y * W + x) * 3 + c] += (rnd(hash32(x + y * 7681u + c * 31u + f * 13007u)) + rnd(hash32(x * 3u + y * 5u + c + f * 7001u + 9)) + rnd(hash32(x * 11u + y * 3u + f * 4093u + c * 17u)) - 1.5f) * S.grain;
            float d = (rnd(hash32(x + y * 4099u + c * 131071u + f * 7919u)) + rnd(hash32(x * 31u + y * 17u + c + f * 104729u + 5)) - 1.f) / 255.f;
            out[((size_t)y * W + x) * 3 + c] = (uint8_t)(clamp1(frame[((size_t)y * W + x) * 3 + c] + d) * 255.f + .5f);
        }
        for (auto& fl : flats) {
            if (fl.a >= .999f) {
                memcpy(out.data(), fl.px, out.size());
                if (!fl.mono) {
                    if (keepColor.empty()) keepColor.assign((size_t)W * H, 1);
                    else fill(keepColor.begin(), keepColor.end(), 1);
                }
            } else {
                for (size_t i = 0; i < out.size(); i++) out[i] = (uint8_t)(out[i] * (1 - fl.a) + fl.px[i] * fl.a + .5f);
                if (!fl.mono) {
                    if (keepColor.empty()) keepColor.assign((size_t)W * H, 0);
                    for (size_t p = 0; p < (size_t)W * H; p++) keepColor[p] = 1;
                }
            }
        }
        drawCaptions(out.data(), W, H, t);
        if (S.monoAccent > 0) for (size_t p = 0, i = 0; i < out.size(); i += 3, p++) {
            if (!keepColor.empty() && keepColor[p]) continue;
            float r = out[i] / 255.f, g = out[i + 1] / 255.f, b = out[i + 2] / 255.f;
            float mx = max(r, max(g, b)), mn = min(r, min(g, b)), df = mx - mn;
            if (df > .0015f && mx > .18f && df / mx > .20f) {
                float h;
                if (mx == r) h = fmodf((g - b) / df + 6.f, 6.f);
                else if (mx == g) h = (b - r) / df + 2.f;
                else h = (r - g) / df + 4.f;
                h *= 60.f;
                if (h >= 5.f && h <= 60.f) {
                    float l = .2126f * r + .7152f * g + .0722f * b;
                    uint8_t L = (uint8_t)(clamp1(l) * 255.f + .5f);
                    out[i] = (uint8_t)((r + (l - r) * S.monoAccent) * 255.f + .5f);
                    out[i + 1] = (uint8_t)((g + (l - g) * S.monoAccent) * 255.f + .5f);
                    out[i + 2] = (uint8_t)((b + (l - b) * S.monoAccent) * 255.f + .5f);
                    if (S.monoAccent >= .999f) out[i] = out[i + 1] = out[i + 2] = L;
                }
            }
        }
        if (scene.fadeOut > 0.001f && t > scene.dur - scene.fadeOut) {
            float k = smooth(clamp1((scene.dur - t) / scene.fadeOut));
            for (size_t i = 0; i < out.size(); i++) out[i] = (uint8_t)(out[i] * k + .5f);
        }
        fwrite(out.data(), 1, out.size(), stdout);
        double el = chrono::duration<double>(chrono::steady_clock::now() - t0).count();
        if (((f - f0) / step) % 30 == 0) fprintf(stderr, "frame %d/%d  %.3f s/frame\n", (f - f0) / step + 1, (f1 - f0 + step - 1) / step, el / ((f - f0) / step + 1));
    }
    return 0;
}
