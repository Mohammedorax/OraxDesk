// Experimental, one instance per capture worker. No network negotiation here.
#pragma once
#include <algorithm>
#include <chrono>
#include <codecapi.h>
#include <d3d11_4.h>
#include <mfapi.h>
#include <mferror.h>
#include <mfidl.h>
#include <memory>
#include <strmif.h>
#include <thread>
#include <vector>
#include <winrt/base.h>

namespace boundary_avc {
using winrt::check_hresult;
using winrt::com_ptr;
struct Runtime {
  Runtime() { check_hresult(MFStartup(MF_VERSION)); }
  ~Runtime() { MFShutdown(); }
};
struct Devices {
  IMFActivate **items = nullptr;
  UINT32 count = 0;
  ~Devices() {
    for (UINT i = 0; i < count; i++)
      items[i]->Release();
    CoTaskMemFree(items);
  }
};
struct Transform {
  com_ptr<ID3D11Device> device;
  com_ptr<ID3D11DeviceContext> context;
  com_ptr<ID3D11VideoDevice> video;
  com_ptr<ID3D11VideoContext> processor;
  com_ptr<ID3D11VideoProcessorEnumerator> formats;
  com_ptr<ID3D11VideoProcessor> converter;
  // The view owns its underlying resource. Never reuse a surface retained
  // by the asynchronous MFT for NV12 prediction.
  com_ptr<ID3D11VideoProcessorInputView> inputView;
  ID3D11Texture2D *inputIdentity = nullptr;
  com_ptr<IMFDXGIDeviceManager> manager;
  com_ptr<IMFTransform> mft;
  com_ptr<IMFMediaEventGenerator> events;
  com_ptr<ICodecAPI> controls;
  UINT w, h, rate, bitrate, seq = 0;
  bool ready = false;
  const char *stage = "init";

  ~Transform() {
    if (mft) {
      mft->ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
      if (auto stop = mft.try_as<IMFShutdown>())
        stop->Shutdown();
    }
  }
  HRESULT set(const GUID &id, ULONG n, bool flag = false) {
    VARIANT value{};
    value.vt = flag ? VT_BOOL : VT_UI4;
    if (flag)
      value.boolVal = n ? VARIANT_TRUE : VARIANT_FALSE;
    else
      value.ulVal = n;
    return controls->SetValue(&id, &value);
  }
  com_ptr<IMFMediaType> type(bool output) {
    com_ptr<IMFMediaType> t;
    check_hresult(MFCreateMediaType(t.put()));
    check_hresult(t->SetGUID(MF_MT_MAJOR_TYPE, MFMediaType_Video));
    check_hresult(t->SetGUID(MF_MT_SUBTYPE,
                             output ? MFVideoFormat_H264 : MFVideoFormat_NV12));
    check_hresult(MFSetAttributeSize(t.get(), MF_MT_FRAME_SIZE, w, h));
    check_hresult(MFSetAttributeRatio(t.get(), MF_MT_FRAME_RATE, rate, 1));
    check_hresult(MFSetAttributeRatio(t.get(), MF_MT_PIXEL_ASPECT_RATIO, 1, 1));
    check_hresult(
        t->SetUINT32(MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive));
    if (output) {
      check_hresult(t->SetUINT32(MF_MT_AVG_BITRATE, bitrate));
      check_hresult(t->SetUINT32(MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main));
    }
    return t;
  }
  void init(ID3D11Device *d, UINT width, UINT height, UINT fps, UINT bps) {
    if (!d || !width || !height || width % 2 || height % 2 || width > 4096 ||
        height > 2160 || !fps || fps > 60 || bps < 100000 || bps > 50000000)
      check_hresult(E_INVALIDARG);
    w = width;
    h = height;
    rate = fps;
    bitrate = bps;
    device.copy_from(d);
    device->GetImmediateContext(context.put());
    context.as<ID3D11Multithread>()->SetMultithreadProtected(TRUE);
    stage = "processor";
    video = device.as<ID3D11VideoDevice>();
    processor = context.as<ID3D11VideoContext>();
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC desc{};
    desc.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
    desc.InputFrameRate = desc.OutputFrameRate = {rate, 1};
    desc.InputWidth = desc.OutputWidth = w;
    desc.InputHeight = desc.OutputHeight = h;
    desc.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
    check_hresult(video->CreateVideoProcessorEnumerator(&desc, formats.put()));
    check_hresult(
        video->CreateVideoProcessor(formats.get(), 0, converter.put()));
    processor->VideoProcessorSetStreamAutoProcessingMode(converter.get(), 0,
                                                         FALSE);
    // Match the software NV12 reference. Avoid driver-dependent HD defaults.
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE rgb{}, yuv{};
    rgb.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255;
    yuv.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235;
    yuv.YCbCr_Matrix = 0; // BT.601
    processor->VideoProcessorSetStreamColorSpace(converter.get(), 0, &rgb);
    processor->VideoProcessorSetOutputColorSpace(converter.get(), &yuv);
    stage = "hardware MFT";
    Devices list;
    MFT_REGISTER_TYPE_INFO in{MFMediaType_Video, MFVideoFormat_NV12};
    MFT_REGISTER_TYPE_INFO out{MFMediaType_Video, MFVideoFormat_H264};
    check_hresult(
        MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER,
                  MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, &in,
                  &out, &list.items, &list.count));
    if (!list.count)
      check_hresult(MF_E_TOPO_CODEC_NOT_FOUND);
    check_hresult(
        list.items[0]->ActivateObject(__uuidof(IMFTransform), mft.put_void()));
    events = mft.as<IMFMediaEventGenerator>();
    controls = mft.as<ICodecAPI>();
    com_ptr<IMFAttributes> attrs;
    check_hresult(mft->GetAttributes(attrs.put()));
    check_hresult(attrs->SetUINT32(MF_TRANSFORM_ASYNC_UNLOCK, TRUE));
    if (!MFGetAttributeUINT32(attrs.get(), MF_SA_D3D11_AWARE, FALSE))
      check_hresult(E_NOINTERFACE);
    stage = "DXGI manager";
    UINT token;
    check_hresult(MFCreateDXGIDeviceManager(&token, manager.put()));
    check_hresult(manager->ResetDevice(d, token));
    check_hresult(mft->ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER,
                                      (ULONG_PTR)manager.get()));
    stage = "types";
    set(CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_CBR);
    set(CODECAPI_AVEncMPVDefaultBPictureCount, 0);
    set(CODECAPI_AVEncMPVGOPSize, rate);
    check_hresult(set(CODECAPI_AVLowLatencyMode, 1, true));
    check_hresult(mft->SetOutputType(0, type(true).get(), 0));
    check_hresult(mft->SetInputType(0, type(false).get(), 0));
    check_hresult(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0));
    check_hresult(mft->ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0));
  }

  void wait(bool output) {
    auto until =
        std::chrono::steady_clock::now() + std::chrono::milliseconds(300);
    while (std::chrono::steady_clock::now() < until) {
      if (!output && ready) {
        ready = false;
        return;
      }
      com_ptr<IMFMediaEvent> e;
      HRESULT hr = events->GetEvent(MF_EVENT_FLAG_NO_WAIT, e.put());
      if (hr == MF_E_NO_EVENTS_AVAILABLE) {
        std::this_thread::sleep_for(std::chrono::milliseconds(1));
        continue;
      }
      check_hresult(hr);
      MediaEventType kind;
      check_hresult(e->GetType(&kind));
      check_hresult(e->GetStatus(&hr));
      check_hresult(hr);
      if (kind == METransformNeedInput)
        ready = true;
      if (kind == METransformHaveOutput) {
        if (!output)
          check_hresult(E_UNEXPECTED);
        return;
      }
    }
    check_hresult(HRESULT_FROM_WIN32(ERROR_TIMEOUT));
  }

  // One submission until complete output. On any exception retire the encoder.
  std::vector<BYTE> frame(ID3D11Texture2D *rgb, bool key) {
    stage = "control";
    if (key && seq)
      check_hresult(set(CODECAPI_AVEncVideoForceKeyFrame, 1));
    stage = "need input";
    wait(false);
    stage = "NV12";
    D3D11_TEXTURE2D_DESC td{};
    rgb->GetDesc(&td);
    if (td.Width != w || td.Height != h)
      check_hresult(E_INVALIDARG);
    com_ptr<ID3D11Texture2D> nv;
    td.Format = DXGI_FORMAT_NV12;
    td.BindFlags = D3D11_BIND_RENDER_TARGET;
    check_hresult(device->CreateTexture2D(&td, nullptr, nv.put()));
    if (rgb != inputIdentity) {
      D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC a{};
      a.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
      com_ptr<ID3D11VideoProcessorInputView> view;
      check_hresult(video->CreateVideoProcessorInputView(
          rgb, formats.get(), &a, view.put()));
      inputView = std::move(view);
      inputIdentity = rgb;
    }
    com_ptr<ID3D11VideoProcessorOutputView> ov;
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC b{};
    b.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
    check_hresult(video->CreateVideoProcessorOutputView(nv.get(), formats.get(),
                                                        &b, ov.put()));
    D3D11_VIDEO_PROCESSOR_STREAM stream{};
    stream.Enable = TRUE;
    stream.pInputSurface = inputView.get();
    check_hresult(processor->VideoProcessorBlt(converter.get(), ov.get(), seq,
                                               1, &stream));
    context->Flush();
    com_ptr<IMFMediaBuffer> buf;
    check_hresult(MFCreateDXGISurfaceBuffer(__uuidof(ID3D11Texture2D), nv.get(),
                                            0, FALSE, buf.put()));
    com_ptr<IMFSample> sample;
    check_hresult(MFCreateSample(sample.put()));
    check_hresult(sample->AddBuffer(buf.get()));
    check_hresult(sample->SetSampleTime(10000000LL * seq / rate));
    check_hresult(sample->SetSampleDuration(10000000LL / rate));
    stage = "submit";
    check_hresult(mft->ProcessInput(0, sample.get(), 0));
    ++seq;
    stage = "output event";
    wait(true);
    stage = "output";
    for (int attempt = 0; attempt < 3; attempt++) {
      MFT_OUTPUT_STREAM_INFO info{};
      check_hresult(mft->GetOutputStreamInfo(0, &info));
      MFT_OUTPUT_DATA_BUFFER data{};
      com_ptr<IMFSample> result;
      if (!(info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES)) {
        com_ptr<IMFMediaBuffer> storage;
        if (info.cbSize > 16777216)
          check_hresult(E_FAIL);
        check_hresult(MFCreateMemoryBuffer(info.cbSize, storage.put()));
        check_hresult(MFCreateSample(result.put()));
        check_hresult(result->AddBuffer(storage.get()));
        data.pSample = result.get();
      }
      DWORD status;
      auto hr = mft->ProcessOutput(0, 1, &data, &status);
      if (data.pEvents)
        data.pEvents->Release();
      if (!result)
        result.attach(data.pSample);
      if (hr == MF_E_TRANSFORM_STREAM_CHANGE) {
        com_ptr<IMFMediaType> changed;
        check_hresult(mft->GetOutputAvailableType(0, 0, changed.put()));
        GUID subtype{};
        check_hresult(changed->GetGUID(MF_MT_SUBTYPE, &subtype));
        if (subtype != MFVideoFormat_H264)
          check_hresult(E_FAIL);
        check_hresult(mft->SetOutputType(0, changed.get(), 0));
        wait(true);
        continue;
      }
      check_hresult(hr);
      if (!result)
        check_hresult(E_FAIL);
      com_ptr<IMFMediaBuffer> compressed;
      check_hresult(result->ConvertToContiguousBuffer(compressed.put()));
      DWORD size;
      check_hresult(compressed->GetCurrentLength(&size));
      if (!size || size > 16777216)
        check_hresult(E_FAIL);
      std::vector<BYTE> bytes(size);
      BYTE *p;
      check_hresult(compressed->Lock(&p, nullptr, nullptr));
      memcpy(bytes.data(), p, size);
      check_hresult(compressed->Unlock());
      return bytes;
    }
    throw winrt::hresult_error(E_FAIL);
  }
};
// The tested Intel MFT accepts live MeanBitRate changes but ignores them.
// Apply a material change at a fresh prediction boundary, coalescing smaller
// fluctuations and requiring sustained headroom before increasing quality.
struct Encoder {
  Runtime runtime;
  UINT rising = 0, falling = 0;
  std::unique_ptr<Transform> active;
  void init(ID3D11Device *device, UINT w, UINT h, UINT rate, UINT bps) {
    rising = falling = 0;
    active = std::make_unique<Transform>();
    active->init(device, w, h, rate, bps);
  }
  std::vector<BYTE> frame(ID3D11Texture2D *rgb, UINT bps, bool key) {
    auto &t = *active;
    auto change = bps > t.bitrate ? bps - t.bitrate : t.bitrate - bps;
    rising = bps > t.bitrate && change >= t.bitrate / 5
                 ? (std::min)(rising + 1, 15u) : 0;
    falling = bps < t.bitrate && change >= t.bitrate / 10
                  ? (std::min)(falling + 1, 3u) : 0;
    // Keep the cooldown even on emergency requests. A large sustained
    // bandwidth drop must not wait for the upward hysteresis.
    if (t.seq >= t.rate && (rising >= 15 || falling >= 3 ||
                            (falling && change >= t.bitrate / 3))) {
      auto device = t.device;
      init(device.get(), t.w, t.h, t.rate, bps);
    }
    return active->frame(rgb, key);
  }
};
} // namespace boundary_avc
