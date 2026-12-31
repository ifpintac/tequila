/* SPDX-License-Identifier: Apache-2.0
 *
 * The C interface of tequila_cycles.h over Cycles' C++ API. Kept thin: it
 * creates nodes, sets sockets by name and moves pixels. Deciding *what* to
 * build is Tequila's job, in Rust. */

#define TEQUILA_CYCLES_BUILD
#include "tequila_cycles.h"

#include "device/device.h"
#include "graph/node.h"
#include "graph/node_type.h"
#include "scene/background.h"
#include "scene/camera.h"
#include "scene/film.h"
#include "scene/hair.h"
#include "scene/image.h"
#include "scene/integrator.h"
#include "scene/light.h"
#include "scene/mesh.h"
#include "scene/object.h"
#include "scene/pass.h"
#include "scene/scene.h"
#include "scene/shader.h"
#include "scene/shader_graph.h"
#include "scene/shader_nodes.h"
#include "scene/volume.h"
#include "session/buffers.h"
#include "session/output_driver.h"
#include "session/session.h"
#include "util/log.h"
#include "util/md5.h"
#include "util/path.h"
#include "util/profiling.h"
#include "util/stats.h"
#include "util/string.h"
#include "util/time.h"
#include "util/transform.h"
#include "util/unique_ptr.h"

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cstring>
#include <deque>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <thread>
#include <utility>
#include <vector>

#ifdef FSC_WITH_OCIO
#  include <OpenColorIO/OpenColorIO.h>
namespace OCIO = OCIO_NAMESPACE;
#endif

using namespace ccl;

namespace {

thread_local std::string last_error;
std::string device_list;

void fail(const std::string &message)
{
  last_error = message;
}

/* Pixels handed over from Tequila, shared by every node that uses them. */
struct Pixels {
  std::string name;
  int width, height, channels;
  /* One of the two. */
  std::vector<float> data;
  std::vector<unsigned char> bytes;
  bool srgb = false;
};

class MemoryLoader : public ImageLoader {
 public:
  explicit MemoryLoader(std::shared_ptr<const Pixels> pixels) : pixels_(std::move(pixels)) {}

  bool load_metadata(const ImageDeviceFeatures & /*features*/, ImageMetaData &metadata) override
  {
    metadata.width = pixels_->width;
    metadata.height = pixels_->height;
    metadata.channels = pixels_->channels;
    const bool bytes = !pixels_->bytes.empty();
    if (bytes) {
      metadata.type = pixels_->channels == 1 ? IMAGE_DATA_TYPE_BYTE : IMAGE_DATA_TYPE_BYTE4;
    }
    else {
      metadata.type = pixels_->channels == 1 ? IMAGE_DATA_TYPE_FLOAT : IMAGE_DATA_TYPE_FLOAT4;
    }
    /* sRGB bytes stay bytes and are decoded in the kernel. */
    metadata.colorspace = (bytes && pixels_->srgb) ? u_colorspace_srgb : u_colorspace_raw;
    metadata.compress_as_srgb = false;
    return true;
  }

  bool load_pixels(const ImageMetaData & /*metadata*/,
                   void *out,
                   const size_t out_size,
                   const bool associate_alpha) override
  {
    /* Cycles' rows run bottom to top; Tequila's top to bottom. */
    const int w = pixels_->width, h = pixels_->height, c = pixels_->channels;
    const size_t row = size_t(w) * c;
    if (out_size < row * h) {
      return false;
    }
    if (!pixels_->bytes.empty()) {
      unsigned char *dst = static_cast<unsigned char *>(out);
      for (int y = 0; y < h; y++) {
        memcpy(dst + size_t(h - 1 - y) * row, pixels_->bytes.data() + size_t(y) * row, row);
      }
      /* Left as they are, even when Cycles asks for associated alpha, as it
       * does for an "unassociated" image, raw or not: a label's bytes come
       * associated already, multiplied on the sRGB curve as Cycles' own
       * loader multiplies an 8-bit PNG's (translate.rs, encode_label). Every
       * other picture is channel-packed, which Cycles never asks to
       * associate. */
      return true;
    }
    float *dst = static_cast<float *>(out);
    for (int y = 0; y < h; y++) {
      memcpy(dst + size_t(h - 1 - y) * row, pixels_->data.data() + size_t(y) * row,
             row * sizeof(float));
    }
    if (associate_alpha && c == 4) {
      for (size_t i = 0; i < size_t(w) * h; i++) {
        float *p = dst + i * 4;
        p[0] *= p[3];
        p[1] *= p[3];
        p[2] *= p[3];
      }
    }
    return true;
  }

  string name() const override
  {
    return pixels_->name;
  }

  bool equals(const ImageLoader &other) const override
  {
    return pixels_ == static_cast<const MemoryLoader &>(other).pixels_;
  }

 private:
  std::shared_ptr<const Pixels> pixels_;
};

/* The colour of the ground shadow (fsc_set_shadow_tint). */
struct ShadowTint {
  std::atomic<float> rgb[3] = {0.0f, 0.0f, 0.0f};
};

/* The shadow tint laid into a tile's combined pixels, as read (w x h RGBA).
 *
 * In an approximate shadow catcher's image the alpha is how much of each
 * pixel an object covers, plus how much of the rest the catcher's shadow
 * darkens: A = a + (1 - a)(1 - m), with m the catcher's light ratio, its
 * pass averaged and clamped as Cycles does (film_calculate_shadow_catcher_
 * matte_with_shadow). The shadow's own part, (1 - a)(1 - m), is then
 * (1 - A)(1 - m) / m. Where m is all but nothing - full shadow, A all but
 * one - that tells nothing of a, and the share of the pixel's samples that
 * reached the catcher stands in for 1 - a: without it the edge of a part
 * standing in its own contact shadow took the whole tint. */
static void tint_shadow(const OutputDriver::Tile &tile, const ShadowTint *tint, std::vector<float> &rgba, int w, int h)
{
  if (tint == nullptr) {
    return;
  }
  const float r = tint->rgb[0], g = tint->rgb[1], b = tint->rgb[2];
  if (r == 0.0f && g == 0.0f && b == 0.0f) {
    return;
  }
  /* Room for the whole tile: a navigating live view writes only the first
   * w x h of it (LiveDriver::keep). */
  const size_t room = size_t(tile.size.x) * tile.size.y;
  std::vector<float> ratio(room * 3);
  if (!tile.get_pass_pixels("catcher", 3, ratio.data())) {
    return;
  }
  std::vector<float> reached(room, 1.0f);
  tile.get_pass_pixels("catcher samples", 1, reached.data());
  const auto unit = [](const float x) { return std::min(std::max(x, 0.0f), 1.0f); };
  for (size_t i = 0; i < size_t(w) * h; i++) {
    const float m = unit((ratio[3 * i] + ratio[3 * i + 1] + ratio[3 * i + 2]) / 3.0f);
    const float open = 1.0f - unit(rgba[4 * i + 3]);
    const float shadow = m > 1e-4f ? unit(open * (1.0f - m) / m) : unit(reached[i]) * (1.0f - m);
    rgba[4 * i] += r * shadow;
    rgba[4 * i + 1] += g * shadow;
    rgba[4 * i + 2] += b * shadow;
  }
}

/* Collects the finished render into a caller's buffer. */
class CaptureDriver : public OutputDriver {
 public:
  float *target = nullptr;
  bool written = false;
  const ShadowTint *tint = nullptr;
  /* The passes kept beside the combined one, by name and width, and what
   * the last render left of each, rows top first (fsc_render_pass). */
  const std::vector<std::pair<std::string, int>> *passes = nullptr;
  std::map<std::string, std::vector<float>> kept;

  void write_render_tile(const Tile &tile) override
  {
    if (!(tile.size == tile.full_size) || target == nullptr) {
      return;
    }
    const int w = tile.size.x, h = tile.size.y;
    std::vector<float> pixels(size_t(w) * h * 4);
    if (!tile.get_pass_pixels("combined", 4, pixels.data())) {
      return;
    }
    tint_shadow(tile, tint, pixels, w, h);
    const size_t row = size_t(w) * 4;
    for (int y = 0; y < h; y++) {
      memcpy(target + size_t(h - 1 - y) * row, pixels.data() + size_t(y) * row,
             row * sizeof(float));
    }
    if (passes != nullptr) {
      for (const auto &[name, channels] : *passes) {
        std::vector<float> buffer(size_t(w) * h * channels);
        if (!tile.get_pass_pixels(name, channels, buffer.data())) {
          continue;
        }
        std::vector<float> &out = kept[name];
        out.resize(buffer.size());
        const size_t pass_row = size_t(w) * channels;
        for (int y = 0; y < h; y++) {
          memcpy(out.data() + size_t(h - 1 - y) * pass_row, buffer.data() + size_t(y) * pass_row,
                 pass_row * sizeof(float));
        }
      }
    }
    written = true;
  }

  /* A watched render's picture so far (fsc_create_watched, fsc_render_preview):
   * the combined pass as it stands, the shadow tinted, shrunk to fit the size
   * the caller last asked for, rows top first. */
  std::mutex preview_mutex;
  std::vector<float> preview;
  int preview_width = 0, preview_height = 0, preview_samples = 0;
  unsigned long long preview_generation = 0;
  /* The size asked for; 0 x 0 while nobody is looking, which makes nothing. */
  std::atomic<int> fit_width{0}, fit_height{0};
  Progress *progress = nullptr;
  /* When the last picture was made, and what it cost. */
  double preview_made = 0.0, preview_cost = 0.0;

  /* Called by Cycles after each stretch of samples, only when the session is
   * not headless: every second or two in a final render, as Blender's own
   * render window is fed. */
  bool update_render_tile(const Tile &tile) override
  {
    const int fit_w = fit_width, fit_h = fit_height;
    if (fit_w <= 0 || fit_h <= 0 || !(tile.size == tile.full_size)) {
      return false;
    }
    /* Reading a pass copies the whole render buffer back from the graphics
     * card, every pass in it: 60 to 100 ms at 1920 x 1080 on an RTX 2060.
     * Kept to one picture a second, and to a hundredth of the render's
     * time. */
    const double begun = time_dt();
    if (preview_made > 0.0 && begun - preview_made < std::max(1.0, 100.0 * preview_cost)) {
      return false;
    }
    const int w = tile.size.x, h = tile.size.y;
    std::vector<float> pixels(size_t(w) * h * 4);
    if (!tile.get_pass_pixels("combined", 4, pixels.data())) {
      return false;
    }
    tint_shadow(tile, tint, pixels, w, h);
    /* Each pixel of the small picture the mean of the pixels it covers, so
     * it shows the noise as it will settle rather than a pick of it. */
    const double scale = std::min({1.0, double(fit_w) / w, double(fit_h) / h});
    const int pw = std::max(1, int(w * scale + 0.5)), ph = std::max(1, int(h * scale + 0.5));
    std::vector<float> small(size_t(pw) * ph * 4);
    for (int y = 0; y < ph; y++) {
      const int y0 = y * h / ph, y1 = std::max(y0 + 1, (y + 1) * h / ph);
      for (int x = 0; x < pw; x++) {
        const int x0 = x * w / pw, x1 = std::max(x0 + 1, (x + 1) * w / pw);
        float sum[4] = {0.0f, 0.0f, 0.0f, 0.0f};
        for (int sy = y0; sy < y1; sy++) {
          const float *row = pixels.data() + (size_t(sy) * w + x0) * 4;
          for (int sx = x0; sx < x1; sx++, row += 4) {
            sum[0] += row[0];
            sum[1] += row[1];
            sum[2] += row[2];
            sum[3] += row[3];
          }
        }
        const float share = 1.0f / float((y1 - y0) * (x1 - x0));
        /* Cycles' rows run bottom to top; Tequila's top to bottom. */
        float *out = small.data() + (size_t(ph - 1 - y) * pw + x) * 4;
        for (int c = 0; c < 4; c++) {
          out[c] = sum[c] * share;
        }
      }
    }
    {
      const std::lock_guard<std::mutex> lock(preview_mutex);
      preview.swap(small);
      preview_width = pw;
      preview_height = ph;
      preview_samples = std::max(1, progress ? progress->get_current_sample() : 0);
      preview_generation++;
    }
    const double now = time_dt();
    preview_made = now;
    preview_cost = now - begun;
    static const bool trace = getenv("TEQUILA_CYCLES_TRACE") != nullptr;
    if (trace) {
      fprintf(stderr, "watched: picture %dx%d of %dx%d at sample %d in %.1f ms\n", pw, ph, w, h,
              preview_samples, preview_cost * 1000.0);
    }
    return true;
  }
};

/* Keeps the newest progressive picture of a live session. */
class LiveDriver : public OutputDriver {
 public:
  std::mutex mutex;
  /* `albedo` and `normal` are empty for a picture that came without them. */
  std::vector<float> pixels, albedo, normal, object;
  int width = 0, height = 0, samples = 0;
  unsigned long long generation = 0;
  Progress *progress = nullptr;
  const ShadowTint *tint = nullptr;
  /* When the latest change was asked for. A tile from a render that started
   * before it shows the view as it was, and is dropped. */
  double requested = 0.0;
  /* How many times Cycles has loaded its render kernels (`fsc_live_kernel_loads`),
   * and the status it last said, to count each load once. A load on a graphics
   * card can compile for minutes, and the view shows nothing new until it ends. */
  std::atomic<int> kernel_loads{0};
  std::string last_status;
  /* Whether the camera is moving (`fsc_live_set_moving`). Its pictures go
   * up undenoised, so their albedo and normal guides are not read back: at
   * a view's size, reading every pass back took 26 ms a picture. (Pausing
   * the session as each was kept, to spare the samples that follow it,
   * cost more in waking it again than it saved.) */
  std::atomic<bool> moving{false};

  /* Cycles hands its last sample over twice, one straight after the other: as
   * the finished tile and then as the display's picture, out of the same
   * buffers (`PathTrace::render_pipeline`). A moving picture has one sample,
   * so every one of them came twice, and the next camera waited for the
   * second: 10 ms of the 38 a picture took. The first is kept and the second
   * let go by. */
  void write_render_tile(const Tile &tile) override
  {
    keep(tile, true);
  }

  bool update_render_tile(const Tile &tile) override
  {
    {
      const std::lock_guard<std::mutex> lock(mutex);
      if (std::exchange(written, false)) {
        return true;
      }
    }
    keep(tile, false);
    return true;
  }

  /* A change is asked for: the picture from before it is not this view, so
   * nothing new is shown until the restarted render has something, and the
   * next one handed over is another picture whichever way it comes. */
  void ask()
  {
    const std::lock_guard<std::mutex> lock(mutex);
    width = 0;
    requested = time_dt();
    written = false;
  }

 private:
  /* Whether the picture kept last came as a finished tile, so that the
   * display's, which follows it, is the same one again. */
  bool written = false;

  /* A moving picture's passes as Cycles writes them, kept from one to the
   * next: memory asked for anew has to be given page by page, which took
   * longer than filling it. Only the session's own thread is here. A still
   * view's are let go of, being a few hundred megabytes on a large screen. */
  std::vector<float> count, rows, object_rows, albedo_rows, normal_rows;
  /* When trace output last told of a kept frame. */
  double last_kept = 0.0;

  /* Cycles' rows run bottom to top; Tequila's top to bottom. */
  static void flip(const std::vector<float> &from, std::vector<float> &to, int w, int h, int c)
  {
    to.resize(size_t(w) * h * c);
    const size_t row = size_t(w) * c;
    for (int y = 0; y < h; y++) {
      memcpy(to.data() + size_t(h - 1 - y) * row, from.data() + size_t(y) * row, row * sizeof(float));
    }
  }

  /* The size of the picture Cycles rendered into a w x h tile, from the
   * tile's sample counts. While it navigates, Cycles renders a smaller
   * picture - the tile's size divided by its resolution divider
   * (scale_buffer_params) - packed from the first pixel, and the rest of the
   * tile, cleared when it restarted, has no samples; but it hands over every
   * pass at the tile's size, with no word of the divider. Read at that size,
   * the small picture came out as strips along the bottom of a black one.
   * The divider is the one whose picture ends where the samples do. False
   * when nothing has a sample. */
  static bool rendered_size(const std::vector<float> &count, int w, int h, int &fw, int &fh)
  {
    const size_t all = size_t(w) * h;
    const auto sampled = [&](const size_t i) { return count[i] > 0.0f; };
    for (int d = 1;; d++) {
      const int cw = std::max(1, w / d), ch = std::max(1, h / d);
      const size_t n = size_t(cw) * ch;
      if (sampled(n - 1) && (n == all || !sampled(n))) {
        fw = cw;
        fh = ch;
        return true;
      }
      if (n == 1) {
        return false;
      }
    }
  }

  void keep(const Tile &tile, const bool finished)
  {
    const int w = tile.size.x, h = tile.size.y;
    if (w <= 0 || h <= 0) {
      return;
    }
    static const bool trace = getenv("TEQUILA_CYCLES_TRACE") != nullptr;
    const double begun = time_dt();
    double started = begun;
    if (progress) {
      /* The session stamps its start time as it applies a reset, so a render
       * that started before the change was asked for is the old view. */
      double total = 0.0, render = 0.0;
      progress->get_time(total, render);
      started = time_dt() - total;
      const std::lock_guard<std::mutex> lock(mutex);
      if (started < requested) {
        if (trace) {
          fprintf(stderr, "live: drop stale %dx%d sample %d (started %.3f < asked %.3f)\n", w, h,
                  progress->get_current_sample(), started, requested);
        }
        return;
      }
    }
    /* The first picture after a change, the one Cycles navigates with, has
     * its samples too: Cycles counts them after showing them, and judged by
     * that count it was dropped as empty, so a view moving faster than
     * Cycles shows its second picture (a tenth of a second) showed none. */
    count.resize(size_t(w) * h);
    int fw = w, fh = h;
    if (tile.get_pass_pixels("sample count", 1, count.data()) && !rendered_size(count, w, h, fw, fh)) {
      if (trace) {
        fprintf(stderr, "live: drop empty %dx%d\n", w, h);
      }
      return;
    }
    const double read = time_dt();
    rows.resize(size_t(w) * h * 4);
    if (!tile.get_pass_pixels("combined", 4, rows.data())) {
      return;
    }
    tint_shadow(tile, tint, rows, fw, fh);
    const bool is_moving = moving.load();
    if (!is_moving) {
      albedo_rows.resize(size_t(w) * h * 3);
      normal_rows.resize(size_t(w) * h * 3);
    }
    const bool guides = !is_moving && tile.get_pass_pixels("albedo", 3, albedo_rows.data()) &&
                        tile.get_pass_pixels("normal", 3, normal_rows.data());
    object_rows.resize(size_t(w) * h);
    const bool objects = tile.get_pass_pixels("object", 1, object_rows.data());
    const std::lock_guard<std::mutex> lock(mutex);
    if (started < requested) {
      /* A change was asked for while the picture was being copied. */
      return;
    }
    written = finished;
    flip(rows, pixels, fw, fh, 4);
    if (guides) {
      flip(albedo_rows, albedo, fw, fh, 3);
      flip(normal_rows, normal, fw, fh, 3);
    }
    else {
      albedo.clear();
      normal.clear();
    }
    if (objects) {
      flip(object_rows, object, fw, fh, 1);
    }
    else {
      object.assign(size_t(fw) * fh, 0.0f);
    }
    width = fw;
    height = fh;
    /* Cycles counts a pass's samples after it shows them, so the count is a
     * pass behind: the picture has at least one. */
    samples = std::max(1, progress ? progress->get_current_sample() : 0);
    generation++;
    if (trace) {
      const double now = time_dt();
      fprintf(stderr, "live: keep %dx%d of %dx%d sample %d in %.1f ms (counts %.1f ms), %.0f ms since the last\n",
              fw, fh, w, h, samples, (now - begun) * 1000.0, (read - begun) * 1000.0,
              last_kept > 0.0 ? (begun - last_kept) * 1000.0 : 0.0);
      last_kept = now;
    }
    if (!is_moving) {
      for (std::vector<float> *pass : {&count, &rows, &object_rows, &albedo_rows, &normal_rows}) {
        std::vector<float>().swap(*pass);
      }
    }
  }
};

const SocketType *find_socket(Node *node, const char *socket)
{
  if (node == nullptr) {
    fail("no node");
    return nullptr;
  }
  const ustring wanted(socket);
  for (const SocketType &input : node->type->inputs) {
    if (input.name == wanted || input.ui_name == wanted) {
      return &input;
    }
  }
  fail(string("node ") + node->type->name.string() + " has no input \"" + socket + "\"");
  return nullptr;
}

Transform to_transform(const float *m)
{
  Transform t;
  t.x = make_float4(m[0], m[1], m[2], m[3]);
  t.y = make_float4(m[4], m[5], m[6], m[7]);
  t.z = make_float4(m[8], m[9], m[10], m[11]);
  return t;
}

bool device_from_name(const char *name, int threads, bool background, DeviceInfo &out);

/* Several devices, one name a line, rendering together: the cards a person
 * chose in Tequila's Preferences, and the processor with them for a final
 * render. A live session leaves the processor out beside a card, as
 * Cycles' multi-device does for an interactive render (it would hold the
 * card back) - here, so that a single card left renders alone rather than
 * as a multi-device of one. */
bool devices_from_lines(const string &text, int threads, bool background, DeviceInfo &out)
{
  vector<DeviceInfo> devices;
  size_t start = 0;
  while (start < text.size()) {
    size_t end = text.find('\n', start);
    if (end == string::npos) {
      end = text.size();
    }
    string line = text.substr(start, end - start);
    start = end + 1;
    while (!line.empty() && (line.back() == '\r' || line.back() == ' ')) {
      line.pop_back();
    }
    while (!line.empty() && line.front() == ' ') {
      line.erase(line.begin());
    }
    if (line.empty()) {
      continue;
    }
    DeviceInfo named;
    if (!device_from_name(line.c_str(), threads, background, named)) {
      return false;
    }
    const vector<DeviceInfo> each = named.multi_devices.empty() ? vector<DeviceInfo>{named} :
                                                                  named.multi_devices;
    for (const DeviceInfo &info : each) {
      bool seen = false;
      for (const DeviceInfo &kept : devices) {
        seen |= kept.id == info.id;
      }
      if (!seen) {
        devices.push_back(info);
      }
    }
  }
  if (!background && devices.size() > 1) {
    devices.erase(std::remove_if(devices.begin(),
                                 devices.end(),
                                 [](const DeviceInfo &info) { return info.type == DEVICE_CPU; }),
                  devices.end());
  }
  if (devices.empty()) {
    fail("no device was named");
    return false;
  }
  out = devices.size() == 1 ? devices.front() : Device::get_multi_device(devices, threads, background);
  return true;
}

/* A device by name. A kind - CUDA, OPTIX, HIP, METAL - takes every card of
 * that kind, rendering together as Blender does with several enabled: a
 * second card was left idle. TEQUILA_CYCLES_ONE_DEVICE keeps to the first,
 * for when one of them misbehaves. An id is that device alone. Several
 * names, a line each, are those devices together (devices_from_lines). */
bool device_from_name(const char *name, int threads, bool background, DeviceInfo &out)
{
  if (strchr(name, '\n') != nullptr) {
    return devices_from_lines(name, threads, background, out);
  }
  const DeviceType type = Device::type_from_string(name);
  if (type != DEVICE_NONE) {
    vector<DeviceInfo> devices = Device::available_devices(DEVICE_MASK(type));
    if (devices.empty()) {
      fail(string("no ") + name + " device is available");
      return false;
    }
    const bool one = getenv("TEQUILA_CYCLES_ONE_DEVICE") != nullptr;
    /* The processor is one device however many cores it has. */
    if (devices.size() > 1 && type != DEVICE_CPU && !one) {
      out = Device::get_multi_device(devices, threads, background);
    }
    else {
      out = devices.front();
    }
    return true;
  }
  for (const DeviceInfo &info : Device::available_devices()) {
    if (info.id == name) {
      out = info;
      return true;
    }
  }
  fail(string("unknown device ") + name);
  return false;
}

#ifdef __APPLE__
/* How many paths a live view on a Mac keeps going at once, for each of the
 * graphics card's cores. Cycles 5.0 gives every session on Metal 4,194,304
 * path states, twice that where memory allows - a third to half a kilobyte
 * each, so 1.5 to 4 GB for as long as the Rendered view showed - whatever
 * the graphics card. Fewer cost speed: each step of Cycles' loop waits for
 * the card, and fewer paths at a time is more steps. A smaller card takes
 * longer over each step, so it needs fewer to keep busy: a number for each
 * core keeps the share of waiting the same, and gives a 10-core Mac mini a
 * quarter of what a 40-core M3 Max keeps (docs/01-RENDERER-CORE.md §14,
 * where it was measured). A final render keeps Cycles' own count. */
constexpr int LIVE_STATES_PER_CORE = 131072;

/* A live view's devices, and each of several rendering together, keep no
 * more path states than LIVE_STATES_PER_CORE says, or than
 * TEQUILA_CYCLES_LIVE_STATES says in all (0 for Cycles' own number). Needs
 * the build script's patch to Cycles (session-states.patch). */
void limit_live_states(DeviceInfo &info)
{
  int states = 0, per_core = LIVE_STATES_PER_CORE;
  if (const char *all = getenv("TEQUILA_CYCLES_LIVE_STATES")) {
    states = std::max(atoi(all), 0);
    per_core = 0;
  }
  info.max_concurrent_states = states;
  info.concurrent_states_per_core = per_core;
  for (DeviceInfo &each : info.multi_devices) {
    each.max_concurrent_states = states;
    each.concurrent_states_per_core = per_core;
  }
}
#endif

}  // namespace

struct FscSession {
  SessionParams session_params;
  SceneParams scene_params;
  /* The points and triangles of meshes cleared from a live scene, by
   * `fsc_clear_scene`, that Cycles may still be tracing. Before the session,
   * so that they outlive its thread, and in deques, which never move what they
   * hold: a vector copies these as it grows, and frees the ones traced. */
  std::deque<array<float3>> traced_points;
  std::deque<array<int>> traced_triangles;
  unique_ptr<Session> session;
  CaptureDriver *capture = nullptr;
  LiveDriver *live = nullptr;
  /* Between fsc_edit_begin and fsc_edit_end the scene mutex is already held
   * by the caller, so the calls in between must not take it again. */
  bool editing = false;
  /* Each light's settings as last tagged (`fsc_edit_end`). */
  std::map<const Geometry *, std::string> light_digests;
  /* Graphs being built, by shader, until committed. */
  std::map<Shader *, unique_ptr<ShaderGraph>> pending;
  /* The ground shadow's colour, and whether the pass it needs is there. */
  ShadowTint tint;
  bool catcher_pass = false;
  std::vector<std::shared_ptr<const Pixels>> images;
  /* A viewplane of the caller's (a shifted or orthographic camera), kept
   * over every fit to the picture's size; none while `left >= right`. */
  float viewplane[4] = {0.0f, 0.0f, 0.0f, 0.0f};
  /* The passes a final render keeps beside the combined one. */
  std::vector<std::pair<std::string, int>> kept;

  Scene *scene()
  {
    return session->scene.get();
  }
};

static FscSession *create(const char *device, int threads, const char *kernel_dir, bool live, bool watched);

/* Cycles' log, and where it finds its GPU kernels: once a process, by the
 * first caller (fsc_init). */
static void init_once(const char *kernel_dir)
{
  static std::once_flag initialised;
  std::call_once(initialised, [&] {
    /* To standard error, which is unbuffered: a log that sits in a buffer
     * when something hangs is no log at all. */
    log_init([](const LogLevel /*level*/, const char *file_line, const char * /*func*/, const char *msg) {
      fprintf(stderr, "cycles %s: %s\n", file_line, msg);
    });
    if (const char *level = getenv("TEQUILA_CYCLES_LOG")) {
      log_level_set(string(level));
    }
    path_init(kernel_dir ? kernel_dir : "");
    /* Cycles keeps the cache folder in a static string it fills on first
     * use, without a lock, and the Metal device's kernel threads ask for it
     * together at the first render: two filling it at once corrupted the
     * heap (an abort in path_cache_get, or NSURL refusing a mangled path in
     * MetalKernelPipeline::compile). Filled once here, before any device
     * exists, they only ever read it. */
    path_cache_get("");
  });
}

/* The scene lock, unless an edit already holds it. */
struct EditLock {
  FscSession *s;
  explicit EditLock(FscSession *session) : s(session)
  {
    if (!s->editing) {
      s->scene()->mutex.lock();
    }
  }
  ~EditLock()
  {
    if (!s->editing) {
      s->scene()->mutex.unlock();
    }
  }
};

static bool start_session(FscSession *s)
{
  s->session = make_unique<Session>(s->session_params, s->scene_params);
  if (s->session->progress.get_error()) {
    fail(s->session->progress.get_error_message());
    return false;
  }
  if (s->session_params.background) {
    auto capture = make_unique<CaptureDriver>();
    capture->tint = &s->tint;
    capture->progress = &s->session->progress;
    s->capture = capture.get();
    s->session->set_output_driver(std::move(capture));
  }
  else {
    auto live = make_unique<LiveDriver>();
    live->progress = &s->session->progress;
    live->tint = &s->tint;
    s->live = live.get();
    s->session->set_output_driver(std::move(live));
    /* What Cycles is doing: each load of its render kernels counted, and with
     * the trace on, every step after each change and when - where a moving
     * picture's time goes outside its samples. */
    {
      LiveDriver *driver = s->live;
      Progress *progress = &s->session->progress;
      static const bool trace = getenv("TEQUILA_CYCLES_TRACE") != nullptr;
      progress->set_update_callback([s, driver, progress] {
        string status, substatus;
        progress->get_status(status, substatus);
        if (status == "Updating Scene") {
          /* Said by Cycles' own thread as it takes up a changed scene, which
           * it holds: the last picture is done, and nothing traces the
           * meshes that were cleared since. */
          s->traced_points.clear();
          s->traced_triangles.clear();
        }
        double requested;
        {
          const std::lock_guard<std::mutex> lock(driver->mutex);
          if (status + substatus == driver->last_status) {
            return;
          }
          const bool was_loading = string_startswith(driver->last_status, "Loading render kernels");
          driver->last_status = status + substatus;
          if (!was_loading && string_startswith(status, "Loading render kernels")) {
            driver->kernel_loads++;
          }
          requested = driver->requested;
        }
        if (trace) {
          fprintf(stderr, "live: %.1f ms after the change: %s%s%s\n", (time_dt() - requested) * 1000.0,
                  status.c_str(), substatus.empty() ? "" : " | ", substatus.c_str());
        }
      });
    }
  }

  /* Denoised mode (Cycles' default for a pass, made explicit): reading it
   * gives the denoised image once the denoiser has run, and the noisy one
   * before, or when denoising is off. A second pass of the same type and mode
   * would be one the denoiser never writes - a picture of zeros. */
  Pass *pass = s->scene()->create_node<Pass>();
  pass->set_name(ustring("combined"));
  pass->set_type(PASS_COMBINED);
  pass->set_mode(PassMode::DENOISED);
  if (!s->session_params.background) {
    /* A live view is denoised by its caller, which needs the guides. */
    Pass *albedo = s->scene()->create_node<Pass>();
    albedo->set_name(ustring("albedo"));
    albedo->set_type(PASS_DENOISING_ALBEDO);
    albedo->set_mode(PassMode::NOISY);
    Pass *normal = s->scene()->create_node<Pass>();
    normal->set_name(ustring("normal"));
    normal->set_type(PASS_DENOISING_NORMAL);
    normal->set_mode(PassMode::NOISY);
    /* Which object each pixel shows, for the caller's selection outline. */
    Pass *object = s->scene()->create_node<Pass>();
    object->set_name(ustring("object"));
    object->set_type(PASS_OBJECT_ID);
    object->set_mode(PassMode::NOISY);
    /* How many samples each pixel has, for the size of the picture
     * (LiveDriver::rendered_size). Adaptive sampling keeps the same pass, so
     * Cycles merges the two: nothing more is rendered or stored. */
    Pass *count = s->scene()->create_node<Pass>();
    count->set_name(ustring("sample count"));
    count->set_type(PASS_SAMPLE_COUNT);
    count->set_mode(PassMode::NOISY);
  }
  return true;
}

extern "C" {

const char *fsc_last_error(void)
{
  return last_error.c_str();
}

void fsc_init(const char *kernel_dir)
{
  init_once(kernel_dir);
}

const char *fsc_devices(void)
{
  device_list.clear();
  for (const DeviceInfo &info : Device::available_devices()) {
    device_list += Device::string_from_type(info.type) + "\t" + info.description + "\t" +
                   info.id + "\n";
  }
  return device_list.c_str();
}

const char *fsc_session_devices(FscSession *s)
{
  static thread_local std::string listed;
  listed.clear();
  const DeviceInfo &device = s->session_params.device;
  const vector<DeviceInfo> each = device.multi_devices.empty() ? vector<DeviceInfo>{device} :
                                                                 device.multi_devices;
  for (const DeviceInfo &info : each) {
    listed += Device::string_from_type(info.type) + "\t" + info.description + "\t" + info.id +
              "\n";
  }
  return listed.c_str();
}

FscSession *fsc_create(const char *device, int threads, const char *kernel_dir)
{
  return create(device, threads, kernel_dir, false, false);
}

FscSession *fsc_create_watched(const char *device, int threads, const char *kernel_dir)
{
  return create(device, threads, kernel_dir, false, true);
}

int fsc_prepare_kernels(const char *device, const char *kernel_dir)
{
  init_once(kernel_dir);
  DeviceInfo info;
  if (!device_from_name(device ? device : "CPU", 0, false, info)) {
    return 0;
  }
  Stats stats;
  Profiler profiler;
  unique_ptr<Device> made = Device::create(info, stats, profiler, true);
  if (!made || made->have_error()) {
    fail(made ? made->error_message() : string("Cycles could not open ") + (device ? device : "CPU"));
    return 0;
  }
  /* What a scene with a Bevel asks for, and nothing that would make another
   * program of it: OptiX builds one module for each of these sets (its
   * shader-raytrace one here), and its pipeline's options follow hair,
   * point clouds and motion blur, none of which this asks for; Metal leaves
   * its raytrace kernel out unless asked for it. A scene that asks for more
   * builds the rest when it renders, as it always did. */
  const uint features = KERNEL_FEATURE_PATH_TRACING | KERNEL_FEATURE_NODE_RAYTRACE;
  if (!made->load_kernels(features)) {
    fail(made->have_error() ? made->error_message() : string("Cycles could not build its kernels"));
    return 0;
  }
  /* Metal compiles in the background after load_kernels returns, as a
   * session waits for it before its first sample. */
  string status;
  while (!made->is_ready(status)) {
    if (made->have_error()) {
      break;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(200));
  }
  if (made->have_error()) {
    fail(made->error_message());
    return 0;
  }
  return 1;
}

void fsc_destroy(FscSession *s)
{
  delete s;
}

FscNode fsc_scene_node(FscSession *s, const char *which)
{
  Scene *scene = s->scene();
  if (strcmp(which, "integrator") == 0) {
    return scene->integrator;
  }
  if (strcmp(which, "film") == 0) {
    return scene->film;
  }
  if (strcmp(which, "background") == 0) {
    return scene->background;
  }
  if (strcmp(which, "camera") == 0) {
    return scene->camera;
  }
  fail(string("no scene node ") + which);
  return nullptr;
}

int fsc_set_float(FscNode handle, const char *socket, float value)
{
  Node *node = static_cast<Node *>(handle);
  const SocketType *input = find_socket(node, socket);
  if (!input) {
    return 0;
  }
  if (input->type != SocketType::FLOAT) {
    fail(string("input ") + socket + " is not a float");
    return 0;
  }
  node->set(*input, value);
  return 1;
}

int fsc_set_float3(FscNode handle, const char *socket, float x, float y, float z)
{
  Node *node = static_cast<Node *>(handle);
  const SocketType *input = find_socket(node, socket);
  if (!input) {
    return 0;
  }
  if (input->type != SocketType::COLOR && input->type != SocketType::VECTOR &&
      input->type != SocketType::POINT && input->type != SocketType::NORMAL)
  {
    fail(string("input ") + socket + " is not a vector or colour");
    return 0;
  }
  node->set(*input, make_float3(x, y, z));
  return 1;
}

int fsc_set_int(FscNode handle, const char *socket, int value)
{
  Node *node = static_cast<Node *>(handle);
  const SocketType *input = find_socket(node, socket);
  if (!input) {
    return 0;
  }
  if (input->type == SocketType::INT || input->type == SocketType::ENUM) {
    node->set(*input, value);
    return 1;
  }
  if (input->type == SocketType::UINT) {
    node->set(*input, uint(value));
    return 1;
  }
  fail(string("input ") + socket + " is not an integer");
  return 0;
}

int fsc_set_bool(FscNode handle, const char *socket, int value)
{
  Node *node = static_cast<Node *>(handle);
  const SocketType *input = find_socket(node, socket);
  if (!input) {
    return 0;
  }
  if (input->type != SocketType::BOOLEAN) {
    fail(string("input ") + socket + " is not a boolean");
    return 0;
  }
  node->set(*input, value != 0);
  return 1;
}

int fsc_set_string(FscNode handle, const char *socket, const char *value)
{
  Node *node = static_cast<Node *>(handle);
  const SocketType *input = find_socket(node, socket);
  if (!input) {
    return 0;
  }
  if (input->type == SocketType::ENUM) {
    const NodeEnum &options = *input->enum_values;
    const ustring name(value);
    if (!options.exists(name)) {
      fail(string("input ") + socket + " has no option " + value);
      return 0;
    }
    node->set(*input, options[name]);
    return 1;
  }
  if (input->type == SocketType::STRING) {
    node->set(*input, ustring(value));
    return 1;
  }
  fail(string("input ") + socket + " is not a string or enum");
  return 0;
}

int fsc_set_transform(FscNode handle, const char *socket, const float *m)
{
  Node *node = static_cast<Node *>(handle);
  const SocketType *input = find_socket(node, socket);
  if (!input) {
    return 0;
  }
  if (input->type != SocketType::TRANSFORM) {
    fail(string("input ") + socket + " is not a transform");
    return 0;
  }
  node->set(*input, to_transform(m));
  return 1;
}

int fsc_object_motion(FscNode handle, int count, const float *m)
{
  Node *node = static_cast<Node *>(handle);
  if (node->type != Object::get_node_type()) {
    fail("only an object moves");
    return 0;
  }
  array<Transform> motion(count > 1 ? count : 0);
  for (size_t i = 0; i < motion.size(); i++) {
    motion[i] = to_transform(m + 12 * i);
  }
  static_cast<Object *>(node)->set_motion(motion);
  return 1;
}

FscNode fsc_shader_new(FscSession *s, const char *name)
{
  const EditLock lock(s);
  /* The world is Cycles' own background shader, edited in place as Blender
   * does: pointing the background at a new shader crashes the update. */
  Shader *shader = strcmp(name, "world") == 0 ? s->scene()->default_background :
                                                s->scene()->create_node<Shader>();
  shader->name = ustring(name);
  s->pending[shader] = make_unique<ShaderGraph>();
  return shader;
}

FscNode fsc_shader_node(FscSession *s, FscNode shader, const char *type)
{
  auto found = s->pending.find(static_cast<Shader *>(shader));
  if (found == s->pending.end()) {
    fail("shader is not open for editing");
    return nullptr;
  }
  ShaderGraph *graph = found->second.get();
  if (strcmp(type, "output") == 0) {
    return graph->output();
  }
  /* The background shader node shares its name with the scene node. */
  const NodeType *node_type = NodeType::find(
      ustring(strcmp(type, "background") == 0 ? "background_shader" : type));
  if (node_type == nullptr || node_type->type != NodeType::SHADER ||
      node_type->create == nullptr)
  {
    fail(string("no shader node type ") + type);
    return nullptr;
  }
  return graph->create_node(node_type);
}

int fsc_connect(FscSession *s,
                FscNode shader,
                FscNode from,
                const char *output,
                FscNode to,
                const char *input)
{
  auto found = s->pending.find(static_cast<Shader *>(shader));
  if (found == s->pending.end()) {
    fail("shader is not open for editing");
    return 0;
  }
  ShaderNode *source = static_cast<ShaderNode *>(from);
  ShaderNode *target = static_cast<ShaderNode *>(to);
  ShaderOutput *out = nullptr;
  ShaderInput *in = nullptr;
  for (ShaderOutput *o : source->outputs) {
    if (string_iequals(o->socket_type.name.string(), output) ||
        string_iequals(o->socket_type.ui_name.string(), output))
    {
      out = o;
    }
  }
  for (ShaderInput *i : target->inputs) {
    if (string_iequals(i->socket_type.name.string(), input) ||
        string_iequals(i->socket_type.ui_name.string(), input))
    {
      in = i;
    }
  }
  if (out == nullptr || in == nullptr) {
    fail(string("cannot connect ") + source->type->name.string() + "." + output + " to " +
         target->type->name.string() + "." + input);
    return 0;
  }
  found->second->connect(out, in);
  return 1;
}

int fsc_shader_commit(FscSession *s, FscNode handle)
{
  Shader *shader = static_cast<Shader *>(handle);
  auto found = s->pending.find(shader);
  if (found == s->pending.end()) {
    fail("shader is not open for editing");
    return 0;
  }
  const EditLock lock(s);
  shader->set_graph(std::move(found->second));
  shader->tag_update(s->scene());
  s->pending.erase(found);
  return 1;
}

int fsc_shader_reopen(FscSession *s, FscNode handle)
{
  Shader *shader = static_cast<Shader *>(handle);
  if (s->pending.count(shader) != 0) {
    fail("shader is open for editing already");
    return 0;
  }
  s->pending[shader] = make_unique<ShaderGraph>();
  return 1;
}

void fsc_set_world(FscSession *s, FscNode shader)
{
  const EditLock lock(s);
  if (shader != s->scene()->default_background) {
    s->scene()->background->set_shader(static_cast<Shader *>(shader));
  }
  s->scene()->background->tag_update(s->scene());
}

int fsc_image(FscSession *s, const char *name, int width, int height, int channels,
              const float *pixels)
{
  if (width <= 0 || height <= 0 || channels < 1 || channels > 4 || pixels == nullptr) {
    fail("bad image");
    return -1;
  }
  auto image = std::make_shared<Pixels>();
  image->name = name ? name : "image";
  image->width = width;
  image->height = height;
  image->channels = channels;
  image->data.assign(pixels, pixels + size_t(width) * height * channels);
  s->images.push_back(std::move(image));
  return int(s->images.size()) - 1;
}

int fsc_image_bytes(FscSession *s, const char *name, int width, int height, int channels,
                    const unsigned char *pixels, int srgb)
{
  if (width <= 0 || height <= 0 || channels < 1 || channels > 4 || pixels == nullptr) {
    fail("bad image");
    return -1;
  }
  auto image = std::make_shared<Pixels>();
  image->name = name ? name : "image";
  image->width = width;
  image->height = height;
  image->channels = channels;
  image->bytes.assign(pixels, pixels + size_t(width) * height * channels);
  image->srgb = srgb != 0;
  s->images.push_back(std::move(image));
  return int(s->images.size()) - 1;
}

void fsc_forget_image(FscSession *s, int image)
{
  if (image >= 0 && image < int(s->images.size())) {
    s->images[image].reset();
  }
}

int fsc_set_image(FscSession *s, FscNode handle, int image)
{
  if (image < 0 || image >= int(s->images.size()) || !s->images[image]) {
    fail("no such image");
    return 0;
  }
  ShaderNode *node = static_cast<ShaderNode *>(handle);
  ImageParams params;
  if (node->type->name == "image_texture") {
    params = static_cast<ImageTextureNode *>(node)->image_params();
  }
  else if (node->type->name == "environment_texture") {
    params = static_cast<EnvironmentTextureNode *>(node)->image_params();
  }
  else {
    fail("only image_texture and environment_texture nodes take images");
    return 0;
  }
  params.colorspace = u_colorspace_raw;
  ImageSlotTextureNode *slot = static_cast<ImageSlotTextureNode *>(node);
  slot->handle = s->scene()->image_manager->add_image(make_unique<MemoryLoader>(s->images[image]),
                                                      params);
  return 1;
}

FscNode fsc_mesh(FscSession *s,
                 int vertex_count,
                 const float *positions,
                 const float *normals,
                 int triangle_count,
                 const int *triangles,
                 const float *uvs,
                 const int *tri_shader,
                 int shader_count,
                 const FscNode *shaders)
{
  const EditLock lock(s);
  Mesh *mesh = s->scene()->create_node<Mesh>();

  array<Node *> used;
  for (int i = 0; i < shader_count; i++) {
    used.push_back_slow(static_cast<Node *>(shaders[i]));
  }
  mesh->set_used_shaders(used);

  array<float3> verts;
  verts.resize(vertex_count);
  for (int i = 0; i < vertex_count; i++) {
    verts[i] = make_float3(positions[3 * i], positions[3 * i + 1], positions[3 * i + 2]);
  }
  mesh->set_verts(verts);
  mesh->reserve_mesh(vertex_count, triangle_count);
  const bool smooth = normals != nullptr;
  for (int t = 0; t < triangle_count; t++) {
    mesh->add_triangle(triangles[3 * t],
                       triangles[3 * t + 1],
                       triangles[3 * t + 2],
                       tri_shader ? tri_shader[t] : 0,
                       smooth);
  }
  if (normals) {
    Attribute *attr = mesh->attributes.add(ATTR_STD_VERTEX_NORMAL);
    float3 *n = attr->data_float3();
    for (int i = 0; i < vertex_count; i++) {
      n[i] = make_float3(normals[3 * i], normals[3 * i + 1], normals[3 * i + 2]);
    }
  }
  if (uvs) {
    Attribute *attr = mesh->attributes.add(ATTR_STD_UV, ustring("UVMap"));
    float2 *uv = attr->data_float2();
    for (int i = 0; i < triangle_count * 3; i++) {
      uv[i] = make_float2(uvs[2 * i], uvs[2 * i + 1]);
    }
  }
  /* Generated coordinates, as Blender's automatic texture space gives them:
   * the bounding box mapped to 0..1, a flat axis reading 0.5. Tequila's
   * renderer computes the same (`SceneSnapshot::generated_at`). */
  if (vertex_count > 0) {
    /* From the caller's positions: `set_verts` took `verts`' data. */
    auto vert = [positions](int i) {
      return make_float3(positions[3 * i], positions[3 * i + 1], positions[3 * i + 2]);
    };
    float3 lo = vert(0), hi = vert(0);
    for (int i = 1; i < vertex_count; i++) {
      lo = min(lo, vert(i));
      hi = max(hi, vert(i));
    }
    const float3 center = (lo + hi) * 0.5f;
    float3 half = (hi - lo) * 0.5f;
    for (int a = 0; a < 3; a++) {
      float &h = a == 0 ? half.x : (a == 1 ? half.y : half.z);
      h = h == 0.0f ? 1.0f : (h < 1e-5f ? 1e-5f : h);
    }
    Attribute *attr = mesh->attributes.add(ATTR_STD_GENERATED);
    float3 *generated = attr->data_float3();
    for (int i = 0; i < vertex_count; i++) {
      generated[i] = (vert(i) - center) / half * 0.5f + make_float3(0.5f, 0.5f, 0.5f);
    }
  }
  return mesh;
}

int fsc_mesh_colors(FscSession *s, FscNode node, int vertex_count, const float *rgba)
{
  const EditLock lock(s);
  Mesh *mesh = static_cast<Mesh *>(node);
  if (mesh == nullptr || rgba == nullptr || vertex_count != int(mesh->get_verts().size())) {
    fail("vertex colours do not match the mesh's vertices");
    return 0;
  }
  Attribute *attr = mesh->attributes.add(ustring("tq_color"), TypeRGBA, ATTR_ELEMENT_VERTEX);
  float4 *colour = attr->data_float4();
  for (int i = 0; i < vertex_count; i++) {
    colour[i] = make_float4(rgba[4 * i], rgba[4 * i + 1], rgba[4 * i + 2], rgba[4 * i + 3]);
  }
  return 1;
}

int fsc_mesh_attribute(FscSession *s, FscNode node, const char *name, int vertex_count, const float *rgba)
{
  const EditLock lock(s);
  Mesh *mesh = static_cast<Mesh *>(node);
  if (mesh == nullptr || rgba == nullptr || name == nullptr || vertex_count != int(mesh->get_verts().size())) {
    fail("a vertex attribute does not match the mesh's vertices");
    return 0;
  }
  Attribute *attr = mesh->attributes.add(ustring(name), TypeRGBA, ATTR_ELEMENT_VERTEX);
  float4 *value = attr->data_float4();
  for (int i = 0; i < vertex_count; i++) {
    value[i] = make_float4(rgba[4 * i], rgba[4 * i + 1], rgba[4 * i + 2], rgba[4 * i + 3]);
  }
  return 1;
}

FscNode fsc_curves(FscSession *s,
                   int curve_count,
                   int points_per_curve,
                   const float *keys,
                   const float *radii,
                   const float *random,
                   FscNode shader)
{
  const EditLock lock(s);
  if (curve_count <= 0 || points_per_curve < 2 || keys == nullptr || radii == nullptr) {
    fail("fibres need at least one curve of two keys");
    return nullptr;
  }
  Hair *hair = s->scene()->create_node<Hair>();
  array<Node *> used;
  used.push_back_slow(static_cast<Node *>(shader));
  hair->set_used_shaders(used);
  /* Straight segments, as Tequila's renderer traces them, and round, so a
   * fibre seen close is a tube; its width is the same either way. */
  hair->curve_shape = CURVE_THICK_LINEAR;
  hair->reserve_curves(curve_count, curve_count * points_per_curve);
  for (int c = 0; c < curve_count; c++) {
    for (int k = 0; k < points_per_curve; k++) {
      const int i = c * points_per_curve + k;
      hair->add_curve_key(make_float3(keys[3 * i], keys[3 * i + 1], keys[3 * i + 2]), radii[i]);
    }
    hair->add_curve(c * points_per_curve, 0);
  }
  if (random) {
    Attribute *attr = hair->attributes.add(ustring("tq_fibre_random"), TypeFloat, ATTR_ELEMENT_CURVE);
    float *value = attr->data_float();
    for (int c = 0; c < curve_count; c++) {
      value[c] = random[c];
    }
  }
  return hair;
}

int fsc_curves_attribute(FscSession *s, FscNode node, const char *name, int curve_count, const float *rgba)
{
  const EditLock lock(s);
  Node *geometry = static_cast<Node *>(node);
  if (geometry == nullptr || geometry->type != Hair::get_node_type() || rgba == nullptr || name == nullptr) {
    fail("a curve attribute is for fibres made by fsc_curves");
    return 0;
  }
  Hair *hair = static_cast<Hair *>(node);
  if (curve_count != int(hair->num_curves())) {
    fail("a curve attribute does not match the fibres' curves");
    return 0;
  }
  Attribute *attr = hair->attributes.add(ustring(name), TypeRGBA, ATTR_ELEMENT_CURVE);
  float4 *value = attr->data_float4();
  for (int c = 0; c < curve_count; c++) {
    value[c] = make_float4(rgba[4 * c], rgba[4 * c + 1], rgba[4 * c + 2], rgba[4 * c + 3]);
  }
  return 1;
}

FscNode fsc_object(FscSession *s, FscNode mesh, const float *m, unsigned visibility,
                   int shadow_catcher)
{
  const EditLock lock(s);
  Object *object = s->scene()->create_node<Object>();
  object->set_geometry(static_cast<Geometry *>(mesh));
  object->set_tfm(to_transform(m));
  uint rays = 0;
  if (visibility & FSC_VISIBLE_CAMERA) {
    rays |= PATH_RAY_CAMERA;
  }
  if (visibility & FSC_VISIBLE_DIFFUSE) {
    rays |= PATH_RAY_DIFFUSE;
  }
  if (visibility & FSC_VISIBLE_GLOSSY) {
    rays |= PATH_RAY_GLOSSY;
  }
  if (visibility & FSC_VISIBLE_TRANSMISSION) {
    rays |= PATH_RAY_TRANSMIT;
  }
  if (visibility & FSC_VISIBLE_SHADOW) {
    rays |= PATH_RAY_SHADOW;
  }
  if (visibility & FSC_VISIBLE_SCATTER) {
    rays |= PATH_RAY_VOLUME_SCATTER;
  }
  object->set_visibility(rays);
  object->set_is_shadow_catcher(shadow_catcher != 0);
  return object;
}

static uint ray_visibility(unsigned visibility)
{
  uint rays = 0;
  if (visibility & FSC_VISIBLE_CAMERA) {
    rays |= PATH_RAY_CAMERA;
  }
  if (visibility & FSC_VISIBLE_DIFFUSE) {
    rays |= PATH_RAY_DIFFUSE;
  }
  if (visibility & FSC_VISIBLE_GLOSSY) {
    rays |= PATH_RAY_GLOSSY;
  }
  if (visibility & FSC_VISIBLE_TRANSMISSION) {
    rays |= PATH_RAY_TRANSMIT;
  }
  if (visibility & FSC_VISIBLE_SHADOW) {
    rays |= PATH_RAY_SHADOW;
  }
  if (visibility & FSC_VISIBLE_SCATTER) {
    rays |= PATH_RAY_VOLUME_SCATTER;
  }
  return rays;
}

FscNode fsc_light(FscSession *s, const char *type, FscNode shader, const float *m,
                  unsigned visibility)
{
  const EditLock lock(s);
  Light *light = s->scene()->create_node<Light>();
  const SocketType *kind = find_socket(light, "light_type");
  const NodeEnum &options = *kind->enum_values;
  if (!options.exists(ustring(type))) {
    fail(string("no light type ") + type);
    s->scene()->delete_node(light);
    return nullptr;
  }
  light->set(*kind, options[ustring(type)]);
  array<Node *> used;
  used.push_back_slow(static_cast<Node *>(shader));
  light->set_used_shaders(used);

  Object *object = s->scene()->create_node<Object>();
  object->set_geometry(light);
  object->set_tfm(to_transform(m));
  object->set_visibility(ray_visibility(visibility));
  /* Counted by shadow catchers, as Blender makes every light: one that is
   * not lights the ground the same with or without the objects on it, so
   * a catcher shows no shadow from it - the sun of an HDRI included. */
  object->set_is_shadow_catcher(true);
  return light;
}

/* The Object a node stands for: itself, or the object holding it - a light
 * is handed out as its Light, and the link sets are its Object's. */
static Object *object_of(FscSession *s, FscNode node)
{
  Node *given = static_cast<Node *>(node);
  for (Object *candidate : s->scene()->objects) {
    if (static_cast<Node *>(candidate) == given || static_cast<Node *>(candidate->get_geometry()) == given) {
      return candidate;
    }
  }
  return nullptr;
}

int fsc_light_linking(FscSession *s, FscNode node, unsigned long long membership, unsigned receiver_set)
{
  const EditLock lock(s);
  Object *object = object_of(s, node);
  if (object == nullptr) {
    fail("light linking: no such object");
    return 0;
  }
  object->set_light_set_membership(membership);
  object->set_receiver_light_set(receiver_set);
  return 1;
}

int fsc_shadow_linking(FscSession *s, FscNode node, unsigned long long membership, unsigned blocker_set)
{
  const EditLock lock(s);
  Object *object = object_of(s, node);
  if (object == nullptr) {
    fail("shadow linking: no such object");
    return 0;
  }
  object->set_shadow_set_membership(membership);
  object->set_blocker_shadow_set(blocker_set);
  return 1;
}

/* The camera's viewplane for its picture's size: the caller's, or the one
 * a plain perspective camera has. */
static void fit_viewplane(FscSession *s, Camera *camera)
{
  camera->compute_auto_viewplane();
  const float *v = s->viewplane;
  if (v[0] < v[1] && v[2] < v[3]) {
    camera->viewplane.left = v[0];
    camera->viewplane.right = v[1];
    camera->viewplane.bottom = v[2];
    camera->viewplane.top = v[3];
    camera->tag_modified();
  }
}

void fsc_camera(FscSession *s, const float *m, float fov, int width, int height)
{
  const EditLock lock(s);
  Camera *camera = s->scene()->camera;
  camera->set_camera_type(CAMERA_PERSPECTIVE);
  camera->set_matrix(to_transform(m));
  camera->set_fov(fov);
  camera->set_full_width(width);
  camera->set_full_height(height);
  fit_viewplane(s, camera);
  camera->need_flags_update = true;
}

void fsc_camera_viewplane(FscSession *s, float left, float right, float bottom, float top)
{
  const EditLock lock(s);
  s->viewplane[0] = left;
  s->viewplane[1] = right;
  s->viewplane[2] = bottom;
  s->viewplane[3] = top;
  Camera *camera = s->scene()->camera;
  fit_viewplane(s, camera);
  camera->need_flags_update = true;
}

int fsc_render(FscSession *s, int width, int height, int samples, float *rgba,
               FscProgress progress, void *user)
{
  if (s->capture == nullptr) {
    fail("fsc_render needs a session from fsc_create, not fsc_create_live");
    return 0;
  }
  BufferParams buffer;
  buffer.width = width;
  buffer.height = height;
  buffer.full_width = width;
  buffer.full_height = height;

  {
    const EditLock lock(s);
    Camera *camera = s->scene()->camera;
    camera->set_full_width(width);
    camera->set_full_height(height);
    fit_viewplane(s, camera);
  }

  s->session_params.samples = samples;
  /* A cancel or error from the last render must not end this one. */
  s->session->progress.reset();
  s->capture->target = rgba;
  s->capture->written = false;
  {
    /* The last render's picture is not this one's. */
    const std::lock_guard<std::mutex> lock(s->capture->preview_mutex);
    s->capture->preview_width = 0;
    s->capture->preview_made = 0.0;
  }
  if (progress) {
    Session *session = s->session.get();
    session->progress.set_update_callback(
        [session, progress, user] { progress(user, float(session->progress.get_progress())); });
  }
  s->session->reset(s->session_params, buffer);
  s->session->start();
  s->session->wait();
  s->session->progress.set_update_callback(nullptr);
  s->capture->target = nullptr;

  if (s->session->progress.get_error()) {
    fail(s->session->progress.get_error_message());
    return 0;
  }
  if (s->session->progress.get_cancel() && !s->capture->written) {
    fail("cancelled before an image was written");
    return 0;
  }
  if (!s->capture->written) {
    fail("the render finished without writing an image");
    return 0;
  }
  return 1;
}

int fsc_render_preview(FscSession *s,
                       int max_width,
                       int max_height,
                       float *rgba,
                       int capacity_pixels,
                       int *width,
                       int *height,
                       int *samples,
                       unsigned long long *generation)
{
  CaptureDriver *capture = s->capture;
  if (capture == nullptr) {
    fail("fsc_render_preview needs a session from fsc_create_watched");
    return 0;
  }
  capture->fit_width = std::max(0, max_width);
  capture->fit_height = std::max(0, max_height);
  if (rgba == nullptr) {
    return 0;
  }
  const std::lock_guard<std::mutex> lock(capture->preview_mutex);
  if (capture->preview_width == 0 || capture->preview_generation == *generation) {
    return 0;
  }
  if (size_t(capture->preview_width) * capture->preview_height > size_t(std::max(0, capacity_pixels))) {
    /* Made at a size asked for before; the next one is at the new size. */
    return 0;
  }
  memcpy(rgba, capture->preview.data(), capture->preview.size() * sizeof(float));
  *width = capture->preview_width;
  *height = capture->preview_height;
  *samples = capture->preview_samples;
  *generation = capture->preview_generation;
  return 1;
}

}  // extern "C"

/* Cycles made to work in Tequila's rendering space, ACEScg: the current
 * OpenColorIO config becomes OCIO's built-in CG config, whose scene_linear
 * role is ACEScg, and Cycles takes its working primaries, luminance and
 * colour matrices from that (ShaderManager::init_xyz_transforms). Left in
 * Rec.709, every colour beyond Rec.709 was clipped where Cycles clamps -
 * gold's reflectance to 1 in red, which turned it yellow. Nothing else in
 * the process uses this OpenColorIO library: Tequila reads OCIO configs
 * itself. */
static bool use_rendering_space()
{
#ifdef FSC_WITH_OCIO
  static std::mutex mutex;
  static int state = 0; /* 0 untried, 1 working, -1 failed. */
  const std::lock_guard<std::mutex> lock(mutex);
  if (state == 0) {
    try {
      OCIO::SetCurrentConfig(OCIO::Config::CreateFromBuiltinConfig("cg-config-latest"));
      const OCIO::ConstColorSpaceRcPtr linear = OCIO::GetCurrentConfig()->getColorSpace(
          "scene_linear");
      state = (linear && string(linear->getName()) == "ACEScg") ? 1 : -1;
    }
    catch (const OCIO::Exception &exception) {
      fprintf(stderr, "Tequila: OpenColorIO: %s\n", exception.what());
      state = -1;
    }
  }
  if (state < 0) {
    fail("Cycles could not be made to work in ACEScg, Tequila's rendering space");
    return false;
  }
  return true;
#else
  fail("this Cycles was built without OpenColorIO, so it cannot work in ACEScg");
  return false;
#endif
}

static FscSession *create(const char *device, int threads, const char *kernel_dir, bool live, bool watched)
{
  if (!use_rendering_space()) {
    return nullptr;
  }
  init_once(kernel_dir);

  auto s = std::make_unique<FscSession>();
  if (!device_from_name(device ? device : "CPU", threads, !live, s->session_params.device)) {
    return nullptr;
  }
  s->session_params.background = !live;
  /* Headless turns off progressive display updates, which are the whole
   * point of a live session, and the pictures a watched render hands out
   * as it goes: Cycles then updates every second or two, as it does for
   * Blender's render window (RenderScheduler, background but not headless);
   * headless, it never does. */
  s->session_params.headless = !live && !watched;
  s->session_params.threads = threads;
  s->session_params.use_auto_tile = false;
  s->session_params.tile_size = 0;
  /* Not for a live view: Tequila sizes the pictures of a moving camera or a
   * scene being edited itself (`app/src/cycles_view.rs`), and Cycles
   * dividing them again rendered as many samples as it divided by. */
  s->session_params.use_resolution_divider = live && getenv("TEQUILA_CYCLES_DIVIDER") != nullptr;
  s->scene_params.shadingsystem = SHADINGSYSTEM_SVM;
#ifdef __APPLE__
  if (live) {
    limit_live_states(s->session_params.device);
  }
#endif
  if (!start_session(s.get())) {
    return nullptr;
  }
  return s.release();
}

extern "C" {

FscSession *fsc_create_live(const char *device, int threads, const char *kernel_dir)
{
  return create(device, threads, kernel_dir, true, false);
}

void fsc_edit_begin(FscSession *s)
{
  if (!s->editing) {
    s->scene()->mutex.lock();
    s->editing = true;
  }
}

void fsc_edit_end(FscSession *s, int width, int height, int samples)
{
  if (!s->editing) {
    s->scene()->mutex.lock();
  }
  else {
    /* Setting a socket marks a node modified but tells no manager; Blender's
     * sync tags each changed object and light itself, and so must this, or a
     * moved object stays where it was. */
    Scene *scene = s->scene();
    for (Object *object : scene->objects) {
      if (object->is_modified()) {
        object->tag_update(scene);
      }
    }
    std::map<const Geometry *, std::string> lights;
    for (Geometry *geometry : scene->geometry) {
      if (geometry->is_light()) {
        /* A light's modified mark is cleared only when the geometry
         * manager runs, and a light change runs the light manager alone:
         * tagged again at every edit, a light kept its mark, and every
         * camera move rebuilt the lights and the light tree and synced the
         * whole scene. Tagged now only when its settings changed. */
        MD5Hash md5;
        geometry->hash(md5);
        std::string digest = md5.get_hex();
        const auto known = s->light_digests.find(geometry);
        if (geometry->is_modified() && (known == s->light_digests.end() || known->second != digest)) {
          static_cast<Light *>(geometry)->tag_update(scene);
        }
        lights[geometry] = std::move(digest);
        continue;
      }
      if (geometry->is_modified()) {
        geometry->tag_update(scene, true);
      }
    }
    /* Only the lights there are now: a deleted light's address may be
     * another's later, which a scene's new node tags anyway. */
    s->light_digests = std::move(lights);
  }
  BufferParams buffer;
  buffer.width = width;
  buffer.height = height;
  buffer.full_width = width;
  buffer.full_height = height;
  Camera *camera = s->scene()->camera;
  camera->set_full_width(width);
  camera->set_full_height(height);
  fit_viewplane(s, camera);
  s->session_params.samples = samples;
  if (s->live) {
    s->live->ask();
  }
  /* Before the scene is unlocked, as Blender does. Cycles lets go of the scene
   * partway through an update to load its render kernels, and begins the
   * update again if the scene changed meanwhile, which it knows by the reset.
   * Unlocked first, the scene could go back to that update before the reset:
   * it went on with shaders it had not numbered, wrote them outside their
   * table, and Tequila closed or the card stopped at an illegal address
   * (tests/rebuilt_while_rendering.rs). Nothing here can wait for the render
   * thread's lock in turn: that thread takes the scene's lock only between
   * pictures, and the reset waits only for the picture it is making. */
  s->session->reset(s->session_params, buffer);
  s->editing = false;
  s->scene()->mutex.unlock();
  s->session->start();
}

void fsc_clear_scene(FscSession *s)
{
  const EditLock lock(s);
  Scene *scene = s->scene();
  s->light_digests.clear();
  /* The volume manager remembers each object it built a volume octree for,
   * by pointer, and Cycles' bulk delete_nodes - unlike delete_node - never
   * tells it. Those objects, freed below, were read again at the next octree
   * build: update_root_indices wrote through a freed object's index, and the
   * Rendered view crashed after a few edits to glass, acrylic or liquids.
   * Forgotten here, while every object is still alive: tag_update(geometry)
   * drops each object that uses the geometry, whatever its shader. */
  for (Geometry *geom : scene->geometry) {
    scene->volume_manager->tag_update(geom);
  }
  std::set<Object *> objects(scene->objects.begin(), scene->objects.end());
  scene->delete_nodes(objects);
  /* On the processor the ray-tracing structure is Embree's, which reads a
   * mesh's points and triangles where the mesh keeps them, and the scene is
   * cleared while Cycles is at a picture of it: freed here, they were read
   * after, and Tequila closed at an import, a delete or a new light in the
   * Rendered view. They are let go of when Cycles comes for the new scene. */
  if (s->live) {
    for (Geometry *geom : scene->geometry) {
      if (geom->is_mesh()) {
        Mesh *mesh = static_cast<Mesh *>(geom);
        s->traced_points.emplace_back().steal_data(mesh->get_verts());
        s->traced_triangles.emplace_back().steal_data(mesh->get_triangles());
      }
    }
  }
  std::set<Geometry *> geometry(scene->geometry.begin(), scene->geometry.end());
  scene->delete_nodes(geometry);
  std::set<Shader *> shaders;
  for (Shader *shader : scene->shaders) {
    if (shader != scene->default_surface && shader != scene->default_volume &&
        shader != scene->default_light && shader != scene->default_background &&
        shader != scene->default_empty)
    {
      shaders.insert(shader);
    }
  }
  scene->delete_nodes(shaders);
  s->pending.clear();
}

int fsc_live_frame(FscSession *s,
                   float *rgba,
                   float *albedo,
                   float *normal,
                   float *object,
                   int capacity_pixels,
                   int *width,
                   int *height,
                   int *samples,
                   unsigned long long *generation)
{
  if (s->live == nullptr) {
    fail("not a live session");
    return 0;
  }
  const std::lock_guard<std::mutex> lock(s->live->mutex);
  if (s->live->generation == *generation || s->live->width == 0) {
    return 0;
  }
  if (size_t(s->live->width) * s->live->height > size_t(capacity_pixels)) {
    fail("the frame does not fit");
    return 0;
  }
  memcpy(rgba, s->live->pixels.data(), s->live->pixels.size() * sizeof(float));
  /* Black where the picture came without them. */
  const size_t guide = size_t(s->live->width) * s->live->height * 3 * sizeof(float);
  const auto hand_over = [guide](const std::vector<float> &from, float *to) {
    if (to && from.empty()) {
      memset(to, 0, guide);
    }
    else if (to) {
      memcpy(to, from.data(), guide);
    }
  };
  hand_over(s->live->albedo, albedo);
  hand_over(s->live->normal, normal);
  if (object) {
    memcpy(object, s->live->object.data(), s->live->object.size() * sizeof(float));
  }
  *width = s->live->width;
  *height = s->live->height;
  *samples = s->live->samples;
  *generation = s->live->generation;
  return 1;
}

const char *fsc_status(FscSession *s)
{
  static thread_local std::string text;
  if (s->session->progress.get_error()) {
    text = "error: " + s->session->progress.get_error_message();
    return text.c_str();
  }
  string status, substatus;
  s->session->progress.get_status(status, substatus);
  text = substatus.empty() ? status : status + ": " + substatus;
  return text.c_str();
}

int fsc_live_kernel_loads(FscSession *s)
{
  return s->live ? s->live->kernel_loads.load() : 0;
}

void fsc_live_set_moving(FscSession *s, int moving)
{
  if (s->live) {
    s->live->moving = moving != 0;
  }
}

void fsc_set_paused(FscSession *s, int paused)
{
  s->session->set_pause(paused != 0);
}

void fsc_cancel(FscSession *s)
{
  s->session->progress.set_cancel("Cancelled");
}

int fsc_rendered_samples(FscSession *s)
{
  return s->session ? s->session->progress.get_current_sample() : 0;
}

void fsc_set_time_limit(FscSession *s, double seconds)
{
  s->session_params.time_limit = seconds > 0.0 ? seconds : 0.0;
}

void fsc_set_shadow_tint(FscSession *s, float r, float g, float b)
{
  s->tint.rgb[0] = r;
  s->tint.rgb[1] = g;
  s->tint.rgb[2] = b;
  if ((r != 0.0f || g != 0.0f || b != 0.0f) && !s->catcher_pass) {
    /* The catcher's light ratio, denoised when the image is (so the two
     * agree), merging with the pass Cycles adds for its own catcher. */
    const EditLock lock(s);
    Pass *pass = s->scene()->create_node<Pass>();
    pass->set_name(ustring("catcher"));
    pass->set_type(PASS_SHADOW_CATCHER);
    pass->set_mode(PassMode::DENOISED);
    Pass *count = s->scene()->create_node<Pass>();
    count->set_name(ustring("catcher samples"));
    count->set_type(PASS_SHADOW_CATCHER_SAMPLE_COUNT);
    count->set_mode(PassMode::NOISY);
    s->catcher_pass = true;
  }
}

int fsc_add_pass(FscSession *s, const char *name, const char *type, int channels, const char *lightgroup)
{
  if (s->capture == nullptr) {
    fail("passes are kept by a final render's session, from fsc_create");
    return 0;
  }
  const NodeEnum *types = Pass::get_type_enum();
  if (!types->exists(ustring(type))) {
    fail(string("no pass type ") + type);
    return 0;
  }
  const EditLock lock(s);
  Pass *pass = s->scene()->create_node<Pass>();
  pass->set_name(ustring(name));
  pass->set_type(PassType((*types)[ustring(type)]));
  pass->set_mode(PassMode::NOISY);
  if (lightgroup != nullptr && lightgroup[0] != '\0') {
    pass->set_lightgroup(ustring(lightgroup));
  }
  s->kept.emplace_back(name, channels);
  s->capture->passes = &s->kept;
  return 1;
}

int fsc_cryptomatte(FscSession *s, int layers)
{
  if (s->capture == nullptr || layers < 1) {
    fail("Cryptomatte is kept by a final render's session, with a layer or more");
    return 0;
  }
  const EditLock lock(s);
  Film *film = s->scene()->film;
  film->set_cryptomatte_passes(CryptomatteType(CRYPT_OBJECT | CRYPT_MATERIAL));
  film->set_cryptomatte_depth(layers);
  /* Object's then material's, the order Cycles writes them in. */
  for (const char *kind : {"CryptoObject", "CryptoMaterial"}) {
    for (int layer = 0; layer < layers; layer++) {
      char name[32];
      snprintf(name, sizeof(name), "%s%02d", kind, layer);
      Pass *pass = s->scene()->create_node<Pass>();
      pass->set_name(ustring(name));
      pass->set_type(PASS_CRYPTOMATTE);
      pass->set_mode(PassMode::NOISY);
      s->kept.emplace_back(name, 4);
    }
  }
  s->capture->passes = &s->kept;
  return 1;
}

int fsc_render_pass(FscSession *s, const char *name, float *out, int count)
{
  if (s->capture == nullptr) {
    fail("no final render to read a pass of");
    return 0;
  }
  const auto found = s->capture->kept.find(name);
  if (found == s->capture->kept.end()) {
    fail(string("the render kept no pass ") + name);
    return 0;
  }
  if (found->second.size() != size_t(count)) {
    fail(string("pass ") + name + " is not that size");
    return 0;
  }
  memcpy(out, found->second.data(), size_t(count) * sizeof(float));
  return 1;
}

FscNode fsc_object_of(FscSession *s, FscNode node)
{
  const EditLock lock(s);
  Object *object = object_of(s, node);
  if (object == nullptr) {
    fail("no object holds that node");
  }
  return object;
}

int fsc_set_name(FscNode node, const char *name)
{
  if (node == nullptr) {
    fail("no node");
    return 0;
  }
  static_cast<Node *>(node)->name = ustring(name);
  return 1;
}

void fsc_clear(FscSession *s)
{
  s->catcher_pass = false;
  s->kept.clear();
  if (s->capture != nullptr) {
    s->capture->kept.clear();
  }
  s->pending.clear();
  s->images.clear();
  s->capture = nullptr;
  s->live = nullptr;
  s->session.reset();
  start_session(s);
}

}  // extern "C"
