#include <chrono>
#ifdef OD_AVC
#include "avc.hpp"

// A single dedicated MTA thread owns each hybrid session. Reuse the RGB
// texture, while the MFT owns its separate NV12 input surfaces.
extern "C" int od_hybrid(const BYTE *rgba, UINT w, UINT h, UINT bps, int key,
                         const BYTE **out, UINT *size) noexcept {
  using namespace boundary_avc;
  struct Worker {
    com_ptr<ID3D11Device> device;
    com_ptr<ID3D11DeviceContext> context;
    com_ptr<ID3D11Texture2D> rgb;
    Encoder encoder;
    std::vector<BYTE> bytes;
    Worker() {
      check_hresult(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
          D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
          nullptr, 0, D3D11_SDK_VERSION, device.put(), nullptr, context.put()));
    }
  };
  static thread_local std::unique_ptr<Worker> worker;
  try {
    const bool prime = !rgba && key == -1;
    if (!rgba && !prime) {
      if (worker) {
        worker.reset();
        winrt::uninit_apartment();
      }
      return 0;
    }
    if (!worker) {
      winrt::init_apartment();
      try { worker = std::make_unique<Worker>(); }
      catch (...) { winrt::uninit_apartment(); throw; }
    }
    auto &s = *worker;
    auto &enc = s.encoder;
    if (!enc.active || enc.active->w != w || enc.active->h != h) {
      enc.init(s.device.get(), w, h, 30, bps);
      D3D11_TEXTURE2D_DESC d{};
      d.Width = w;
      d.Height = h;
      d.MipLevels = d.ArraySize = d.SampleDesc.Count = 1;
      d.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
      d.BindFlags = D3D11_BIND_RENDER_TARGET;
      s.rgb = nullptr;
      check_hresult(s.device->CreateTexture2D(&d, nullptr, s.rgb.put()));
      key = 1;
    }
    // A prime command allocates resources only, never uploads or encodes.
    if (prime) return 1;
    s.context->UpdateSubresource(s.rgb.get(), 0, nullptr, rgba, w * 4, 0);
    s.bytes = enc.frame(s.rgb.get(), bps, key != 0);
    *out = s.bytes.data();
    *size = static_cast<UINT>(s.bytes.size());
    return enc.active->seq == 1 || key ? 2 : 1;
  } catch (...) { return -1; }
}
#endif
#include <d3d11.h>
#include <d3dcompiler.h>
#include <dxgi1_2.h>
#include <memory>
#include <thread>
#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>
#include <windows.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>
using namespace winrt;
using namespace winrt::Windows::Graphics::Capture;
using namespace winrt::Windows::Graphics::DirectX;
using Clock = std::chrono::steady_clock;
// Consumed on the owning capture thread immediately after an FFI failure.
static thread_local HRESULT captureError = S_OK;
extern "C" uint32_t od_capture_error() noexcept {
  return static_cast<uint32_t>(captureError);
}
static uint64_t us(Clock::time_point t) {
  return std::chrono::duration_cast<std::chrono::microseconds>(Clock::now() - t)
      .count();
}
static const char shader[] = R"(
struct V{float4 pos:SV_Position;float2 uv:TEXCOORD;};
V vs(uint n:SV_VertexID){V o;o.uv=float2((n<<1)&2,n&2);o.pos=float4(o.uv*float2(2,-2)+float2(-1,1),0,1);return o;}
Texture2D tex;SamplerState samp;
float4 ps(V v):SV_Target{
float2 d=fwidth(v.uv)*0.25;
float2 e=float2(d.x,-d.y);
return float4((tex.Sample(samp,v.uv+d)+tex.Sample(samp,v.uv-d)+tex.Sample(samp,v.uv+e)+tex.Sample(samp,v.uv-e)).rgb*.25,1);}
float4 exact(V v):SV_Target{return float4(tex.Sample(samp,v.uv).rgb,1);}
)";
struct Capture {
  handle ready{CreateEventW(nullptr, FALSE, FALSE, nullptr)};
  com_ptr<ID3D11Device> dev;
  com_ptr<ID3D11DeviceContext> ctx;
  com_ptr<IDXGIOutputDuplication> dup;
  Direct3D11CaptureFramePool pool{nullptr};
  GraphicsCaptureSession session{nullptr};
  com_ptr<ID3D11Texture2D> src, out, stage;
  com_ptr<ID3D11ShaderResourceView> view;
  com_ptr<ID3D11RenderTargetView> target;
  com_ptr<ID3D11VertexShader> vs;
  com_ptr<ID3D11PixelShader> ps;
  com_ptr<ID3D11SamplerState> sampler;
  UINT w, h, x, y;
  RECT rect;
  bool pointer = false;
#ifdef OD_AVC
  std::unique_ptr<boundary_avc::Encoder> encoder;
  std::vector<BYTE> packet;
  UINT bitrate = 0;
  bool key = false;
#endif
  ~Capture() {
    try {
      if (session)
        session.Close();
      if (pool)
        pool.Close();
    } catch (...) {
    }
  }
  void init(UINT id, UINT width, UINT height, UINT destW, UINT destH,
            bool wgc) {
    w = width;
    h = height;
    x = destW;
    y = destH;
    com_ptr<IDXGIFactory1> factory;
    check_hresult(
        CreateDXGIFactory1(__uuidof(IDXGIFactory1), factory.put_void()));
    com_ptr<IDXGIAdapter1> adapter;
    com_ptr<IDXGIOutput> output;
    DXGI_OUTPUT_DESC info{};
    for (UINT i = 0; !output; i++) {
      adapter = nullptr;
      check_hresult(factory->EnumAdapters1(i, adapter.put()));
      for (UINT j = 0; SUCCEEDED(adapter->EnumOutputs(j, output.put())); j++) {
        check_hresult(output->GetDesc(&info));
        if (UINT(uintptr_t(info.Monitor)) == id && info.AttachedToDesktop)
          break;
        output = nullptr;
      }
    }
    rect = info.DesktopCoordinates;
    if (UINT(rect.right - rect.left) != w || UINT(rect.bottom - rect.top) != h)
      throw hresult_error(E_FAIL);
    check_hresult(D3D11CreateDevice(adapter.get(), D3D_DRIVER_TYPE_UNKNOWN,
                                    nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                                    nullptr, 0, D3D11_SDK_VERSION, dev.put(),
                                    nullptr, ctx.put()));
    if (wgc) {
      if (!GraphicsCaptureSession::IsSupported())
        throw hresult_error(E_FAIL);
      GraphicsCaptureItem item{nullptr};
      check_hresult(get_activation_factory<GraphicsCaptureItem,
                                           IGraphicsCaptureItemInterop>()
                        ->CreateForMonitor(info.Monitor,
                                           guid_of<GraphicsCaptureItem>(),
                                           put_abi(item)));
      com_ptr<::IInspectable> wrapper;
      check_hresult(CreateDirect3D11DeviceFromDXGIDevice(
          dev.as<IDXGIDevice>().get(), wrapper.put()));
      pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
          wrapper.as<Direct3D11::IDirect3DDevice>(),
          DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, item.Size());
      session = pool.CreateCaptureSession(item);
      session.StartCapture();
    } else {
      if (info.Rotation != DXGI_MODE_ROTATION_IDENTITY)
        throw hresult_error(E_FAIL);
      check_hresult(
          output.as<IDXGIOutput1>()->DuplicateOutput(dev.get(), dup.put()));
    }
    D3D11_TEXTURE2D_DESC d{};
    d.Width = w;
    d.Height = h;
    d.MipLevels = d.ArraySize = d.SampleDesc.Count = 1;
    d.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
    d.BindFlags = D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET;
    d.MiscFlags = D3D11_RESOURCE_MISC_GDI_COMPATIBLE;
    check_hresult(dev->CreateTexture2D(&d, nullptr, src.put()));
    check_hresult(
        dev->CreateShaderResourceView(src.get(), nullptr, view.put()));
    d.MiscFlags = 0;
    d.Width = x;
    d.Height = y;
    d.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    d.BindFlags = D3D11_BIND_RENDER_TARGET;
    check_hresult(dev->CreateTexture2D(&d, nullptr, out.put()));
    check_hresult(
        dev->CreateRenderTargetView(out.get(), nullptr, target.put()));
    d.BindFlags = 0;
    d.Usage = D3D11_USAGE_STAGING;
    d.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
    check_hresult(dev->CreateTexture2D(&d, nullptr, stage.put()));
    auto compile = [](const char *entry, const char *profile) {
      com_ptr<ID3DBlob> code;
      check_hresult(D3DCompile(shader, sizeof(shader) - 1, nullptr, nullptr,
                               nullptr, entry, profile, 0, 0, code.put(),
                               nullptr));
      return code;
    };
    auto a = compile("vs", "vs_4_0"),
         b = compile(w == x && h == y ? "exact" : "ps", "ps_4_0");
    check_hresult(dev->CreateVertexShader(
        a->GetBufferPointer(), a->GetBufferSize(), nullptr, vs.put()));
    check_hresult(dev->CreatePixelShader(
        b->GetBufferPointer(), b->GetBufferSize(), nullptr, ps.put()));
    D3D11_SAMPLER_DESC sd{};
    sd.Filter = D3D11_FILTER_MIN_MAG_MIP_LINEAR;
    sd.AddressU = sd.AddressV = sd.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
    sd.ComparisonFunc = D3D11_COMPARISON_NEVER;
    check_hresult(dev->CreateSamplerState(&sd, sampler.put()));
    D3D11_VIEWPORT vp{0, 0, float(x), float(y), 0, 1};
    ctx->RSSetViewports(1, &vp);
    ctx->IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
    ctx->VSSetShader(vs.get(), nullptr, 0);
    ctx->PSSetShader(ps.get(), nullptr, 0);
    auto s = sampler.get();
    ctx->PSSetSamplers(0, 1, &s);
    auto r = target.get();
    ctx->OMSetRenderTargets(1, &r, nullptr);
  }

  void copy(ID3D11Texture2D *frame) {
    D3D11_TEXTURE2D_DESC d{};
    frame->GetDesc(&d);
    if (d.Width != w || d.Height != h ||
        d.Format != DXGI_FORMAT_B8G8R8A8_UNORM || d.ArraySize != 1 ||
        d.MipLevels != 1 || d.SampleDesc.Count != 1)
      throw hresult_error(E_FAIL);
    ctx->CopyResource(src.get(), frame);
  }

  // Metadata belongs to the acquired surface. Read it before ReleaseFrame.
  DXGI_OUTDUPL_MOVE_RECT moves[128]{};
  RECT dirty[130]{}, lastPointer{};
  UINT moveCount = 0, dirtyCount = 0;
  bool complete = false;
  void damage(const DXGI_OUTDUPL_FRAME_INFO &info) {
    UINT a = 0, b = 0;
    complete = false;
    if (info.TotalMetadataBufferSize == 0 ||
        FAILED(dup->GetFrameMoveRects(sizeof(moves), moves, &a)) ||
        FAILED(dup->GetFrameDirtyRects(128 * sizeof(RECT), dirty, &b)) ||
        a > sizeof(moves) || b > 128 * sizeof(RECT) || a % sizeof(moves[0]) ||
        b % sizeof(RECT))
      return;
    moveCount = a / sizeof(moves[0]);
    dirtyCount = b / sizeof(RECT);
    complete = moveCount + dirtyCount > 0;
    if (!IsRectEmpty(&lastPointer))
      dirty[dirtyCount++] = lastPointer;
  }
  void cursor() {
    CURSORINFO c{sizeof(c)};
    ICONINFO icon{};
    if (!GetCursorInfo(&c) || !(c.flags & CURSOR_SHOWING) ||
        !GetIconInfo(c.hCursor, &icon))
      return;
    BITMAP bitmap{};
    if (GetObjectW(icon.hbmColor ? icon.hbmColor : icon.hbmMask, sizeof(bitmap),
                   &bitmap)) {
      auto left = c.ptScreenPos.x - rect.left - int(icon.xHotspot);
      auto top = c.ptScreenPos.y - rect.top - int(icon.yHotspot);
      RECT area{left, top, left + bitmap.bmWidth,
                top + (icon.hbmColor ? bitmap.bmHeight : bitmap.bmHeight / 2)};
      RECT bounds{0, 0, LONG(w), LONG(h)};
      if (IntersectRect(&lastPointer, &bounds, &area) && complete)
        dirty[dirtyCount++] = lastPointer;
    } else
      complete = false;
    if (icon.hbmColor)
      DeleteObject(icon.hbmColor);
    if (icon.hbmMask)
      DeleteObject(icon.hbmMask);
    auto surface = src.as<IDXGISurface1>();
    HDC dc{};
    check_hresult(surface->GetDC(FALSE, &dc));
    DrawIconEx(dc, c.ptScreenPos.x - rect.left - int(icon.xHotspot),
               c.ptScreenPos.y - rect.top - int(icon.yHotspot), c.hCursor, 0, 0,
               0, nullptr, DI_NORMAL);
    check_hresult(surface->ReleaseDC(nullptr));
  }
  int next(unsigned char *dst, uint64_t *times, uint64_t *draw) {
    auto t = Clock::now();
    if (dup) {
      DXGI_OUTDUPL_FRAME_INFO info{};
      com_ptr<IDXGIResource> res;
      HRESULT hr = dup->AcquireNextFrame(100, &info, res.put());
      if (hr == DXGI_ERROR_WAIT_TIMEOUT)
        return 0;
      check_hresult(hr);
      times[0] = us(t);
      t = Clock::now();
      // On exception the caller drops the entire duplication.
      copy(res.as<ID3D11Texture2D>().get());
      damage(info);
      SetRectEmpty(&lastPointer);
      check_hresult(dup->ReleaseFrame());
      if (info.LastMouseUpdateTime.QuadPart)
        pointer = info.PointerPosition.Visible;
      if (pointer)
        cursor();
    } else {
      auto frame = pool.TryGetNextFrame();
      while (!frame) {
        if (us(t) > 100000)
          return 0;
        std::this_thread::sleep_for(std::chrono::milliseconds(2));
        frame = pool.TryGetNextFrame();
      }
      auto newer = pool.TryGetNextFrame();
      if (newer)
        frame = newer;
      times[0] = us(t);
      t = Clock::now();
      auto size = frame.ContentSize();
      if (UINT(size.Width) != w || UINT(size.Height) != h)
        return -1;
      com_ptr<ID3D11Texture2D> tex;
      check_hresult(
          frame.Surface()
              .as<::Windows::Graphics::DirectX::Direct3D11::
                      IDirect3DDxgiInterfaceAccess>()
              ->GetInterface(__uuidof(ID3D11Texture2D), tex.put_void()));
      copy(tex.get());
    }
    times[1] = us(t);
    return render(dst, times, draw);
  }
  int render(unsigned char *dst, uint64_t *times, uint64_t *draw) {
    auto t = Clock::now();
    // GPU timestamps are enabled only for the opt-in diagnostic.
    com_ptr<ID3D11Query> disjoint, begin, end;
    if (draw) {
      D3D11_QUERY_DESC desc{D3D11_QUERY_TIMESTAMP_DISJOINT, 0};
      check_hresult(dev->CreateQuery(&desc, disjoint.put()));
      desc.Query = D3D11_QUERY_TIMESTAMP;
      check_hresult(dev->CreateQuery(&desc, begin.put()));
      check_hresult(dev->CreateQuery(&desc, end.put()));
      ctx->Begin(disjoint.get());
      ctx->End(begin.get());
    }
    auto v = view.get();
    ctx->PSSetShaderResources(0, 1, &v);
    ctx->Draw(3, 0);
    if (draw) {
      ctx->End(end.get());
      ctx->End(disjoint.get());
    }
    v = nullptr;
    ctx->PSSetShaderResources(0, 1, &v);
    times[2] = us(t);
#ifdef OD_AVC
    if (bitrate) {
      try {
        if (!encoder) {
          encoder = std::make_unique<boundary_avc::Encoder>();
          encoder->init(dev.get(), x, y, 30, bitrate);
        }
        packet = encoder->frame(out.get(), bitrate, key);
        return encoder->active->seq == 1 ? 3 : 2;
      } catch (...) {
        // Retire all pending predictions. Read this very image back for
        // the normal independent software path, even on a static desktop.
        encoder.reset();
      }
    }
#endif
    t = Clock::now();
    ctx->CopyResource(stage.get(), out.get());
    // Queue completion on the device. Only the capture worker waits.
    if (ready) {
      check_hresult(dev.as<IDXGIDevice2>()->EnqueueSetEvent(ready.get()));
      const auto status = WaitForSingleObject(ready.get(), 250);
      if (status != WAIT_OBJECT_0) {
        captureError = status == WAIT_FAILED ? HRESULT_FROM_WIN32(GetLastError())
                                             : HRESULT_FROM_WIN32(ERROR_TIMEOUT);
        return -1;
      }
    } else
      ctx->Flush();
    D3D11_MAPPED_SUBRESOURCE mapped{};
    for (;;) {
      auto hr = ctx->Map(stage.get(), 0, D3D11_MAP_READ,
                         D3D11_MAP_FLAG_DO_NOT_WAIT, &mapped);
      if (hr != DXGI_ERROR_WAS_STILL_DRAWING) {
        check_hresult(hr);
        break;
      }
      if (us(t) > 250000) {
        captureError = DXGI_ERROR_WAS_STILL_DRAWING;
        return -1;
      }
      std::this_thread::sleep_for(std::chrono::milliseconds(1));
    }
    times[3] = us(t);
    t = Clock::now();
    for (UINT row = 0; row < y; row++)
      memcpy(dst + row * x * 4,
             static_cast<unsigned char *>(mapped.pData) + row * mapped.RowPitch,
             x * 4);
    ctx->Unmap(stage.get(), 0);
    times[4] = us(t);
    if (draw) {
      UINT64 a{}, b{};
      D3D11_QUERY_DATA_TIMESTAMP_DISJOINT freq{};
      if (ctx->GetData(disjoint.get(), &freq, sizeof(freq), 0) == S_OK &&
          !freq.Disjoint && freq.Frequency &&
          ctx->GetData(begin.get(), &a, sizeof(a), 0) == S_OK &&
          ctx->GetData(end.get(), &b, sizeof(b), 0) == S_OK && b >= a)
        *draw = (b - a) * 1000000000ULL / freq.Frequency;
    }
    return 1;
  }
};
// Six signed coordinates per record. Source (-1,-1) identifies a dirty rect.
extern "C" int od_damage(Capture *c, int *out, UINT capacity) noexcept {
  if (!c->complete || c->moveCount + c->dirtyCount > capacity)
    return -1;
  auto record = [&](LONG x, LONG y, const RECT &r) {
    *out++ = x;
    *out++ = y;
    *out++ = r.left;
    *out++ = r.top;
    *out++ = r.right;
    *out++ = r.bottom;
  };
  for (UINT i = 0; i < c->moveCount; i++) {
    auto &m = c->moves[i];
    record(m.SourcePoint.x, m.SourcePoint.y, m.DestinationRect);
  }
  for (UINT i = 0; i < c->dirtyCount; i++)
    record(-1, -1, c->dirty[i]);
  return c->moveCount + c->dirtyCount;
}
extern "C" Capture *od_create(UINT id, UINT w, UINT h, UINT x, UINT y,
                              int wgc) noexcept {
  try {
    captureError = S_OK;
    init_apartment();
  } catch (...) {
    captureError = to_hresult();
    return nullptr;
  }
  try {
    auto c = std::make_unique<Capture>();
    c->init(id, w, h, x, y, wgc != 0);
    return c.release();
  } catch (...) {
    captureError = to_hresult();
    uninit_apartment();
    return nullptr;
  }
}
extern "C" void od_destroy(Capture *c) noexcept {
  delete c;
  uninit_apartment();
}
#ifdef OD_AVC
extern "C" int od_avc(Capture *c, BYTE *rgba, UINT bps, int key,
                      const BYTE **data, UINT *size) noexcept {
  uint64_t times[5]{};
  c->bitrate = bps;
  c->key = key != 0;
  try {
    int result = c->next(rgba, times, nullptr);
    c->bitrate = 0;
    if (result == 2 || result == 3) {
      *data = c->packet.data();
      *size = static_cast<UINT>(c->packet.size());
    }
    return result;
  } catch (...) {
    c->bitrate = 0;
    return -1;
  }
}
#endif
extern "C" int od_next(Capture *c, unsigned char *dst, uint64_t *times,
                       uint64_t *draw) noexcept {
  try {
    captureError = S_OK;
    return c->next(dst, times, draw);
  } catch (...) {
    captureError = to_hresult();
    if (c->dev) {
      const auto reason = c->dev->GetDeviceRemovedReason();
      if (FAILED(reason)) captureError = reason;
    }
    return -1;
  }
}
// Test-only caller supplies the same opaque BGRA pixels as the CPU reference.
extern "C" int od_compare(Capture *c, const unsigned char *bgra,
                          unsigned char *dst) noexcept {
  try {
    uint64_t times[5]{};
    c->ctx->UpdateSubresource(c->src.get(), 0, nullptr, bgra, c->w * 4, 0);
    return c->render(dst, times, nullptr);
  } catch (...) {
    return -1;
  }
}
