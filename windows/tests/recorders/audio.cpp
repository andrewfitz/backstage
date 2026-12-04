#include "common.h"

#include <mmdeviceapi.h>
#include <audioclient.h>
#include <audioclientactivationparams.h>
#include <avrt.h>
#include <tlhelp32.h>
#include <ks.h>
#include <ksmedia.h>
#include <wrl/client.h>
#include <wrl/implements.h>
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <memory>
#include <numbers>
#include <vector>

#pragma comment(lib, "avrt.lib")

using Microsoft::WRL::ComPtr;

static constexpr std::array<unsigned, 2> markerHz{1300, 2300};

enum Operation : LONG {
    startup, capture_start, silent_start, silent_fill, capture_poll, capture_read,
    capture_copy, capture_release, analyze, packet_output, capture_clock, renderer_clock,
    capture_stop, renderer_stop, output_finish
};

static volatile LONG operation = startup;
static DWORD recorderThread = 0;
static HMODULE recorderImage = nullptr;

static void mark(Operation value) noexcept {
    if (recorderThread) InterlockedExchange(&operation, value);
}

static LONG WINAPI logUnhandled(EXCEPTION_POINTERS* pointers) noexcept {
    if (!pointers || !pointers->ExceptionRecord) return EXCEPTION_CONTINUE_SEARCH;
    const auto& fault = *pointers->ExceptionRecord;
    if (fault.ExceptionCode != EXCEPTION_ACCESS_VIOLATION) return EXCEPTION_CONTINUE_SEARCH;
    char line[192]{};
    char* cursor = line;
    auto literal = [&cursor](const char* text) {
        while (*text) *cursor++ = *text++;
    };
    auto hex = [&cursor](UINT64 value, int width) {
        constexpr char digits[] = "0123456789abcdef";
        for (int index = width - 1; index >= 0; --index)
            *cursor++ = digits[(value >> (index * 4)) & 0xf];
    };
    literal("E11 recorder fault code=0x");
    hex(fault.ExceptionCode, 8);
    literal(" image=0x");
    hex(reinterpret_cast<UINT_PTR>(recorderImage), 16);
    literal(" pc=0x");
    hex(reinterpret_cast<UINT_PTR>(fault.ExceptionAddress), 16);
    literal(" operation=0x");
    hex(GetCurrentThreadId() == recorderThread
        ? static_cast<DWORD>(InterlockedCompareExchange(&operation, 0, 0)) : 0xffffffffu, 8);
    if (fault.NumberParameters >= 2) {
        literal(" access=0x");
        hex(fault.ExceptionInformation[0], 2);
        literal(" address=0x");
        hex(fault.ExceptionInformation[1], 16);
    }
    literal("\r\n");
    DWORD written = 0;
    WriteFile(GetStdHandle(STD_ERROR_HANDLE), line, static_cast<DWORD>(cursor - line),
              &written, nullptr);
    // Leave termination and Windows crash reporting to the operating system.
    return EXCEPTION_CONTINUE_SEARCH;
}

struct Apartment {
    Apartment() {
        check(CoInitializeEx(nullptr, COINIT_MULTITHREADED), "initialize COM");
    }

    ~Apartment() {
        CoUninitialize();
    }
};

class CausalRecorderScheduling {
    HANDLE task{};

public:
    DWORD index{};

    explicit CausalRecorderScheduling(bool causal) {
        if (causal) {
            task = AvSetMmThreadCharacteristicsW(L"Audio", &index);
            if (!task) {
                std::fprintf(stderr, "register causal recorder with MMCSS failed (%lu)\n",
                             GetLastError());
                throw std::runtime_error("register causal recorder with MMCSS");
            }
        }
    }

    CausalRecorderScheduling(const CausalRecorderScheduling&) = delete;
    CausalRecorderScheduling& operator=(const CausalRecorderScheduling&) = delete;

    bool revert() noexcept {
        if (task && !AvRevertMmThreadCharacteristics(task)) {
            std::fprintf(stderr, "revert causal recorder MMCSS registration failed (%lu)\n",
                         GetLastError());
            return false;
        }
        task = nullptr;
        return true;
    }

    ~CausalRecorderScheduling() {
        revert();
    }
};

struct Bin {
    double coefficient{};
    double previous{};
    double prior{};

    void add(double sample) {
        const double next = sample + coefficient * previous - prior;
        prior = previous;
        previous = next;
    }

    double amplitude(UINT32 frames) const {
        const auto power = previous * previous + prior * prior - coefficient * previous * prior;
        return 2 * std::sqrt(std::max(0.0, power)) / frames;
    }
};

struct ClockProbe {
    ComPtr<IAudioClock> stream;
    ComPtr<IAudioClock2> device;
    UINT64 streamFrequency = 0;
    long long qpcFrequency = 0;
    DWORD characteristics = 0;
    HRESULT service = E_NOINTERFACE;
    HRESULT frequencyResult = E_NOINTERFACE;
    HRESULT characteristicsResult = E_NOINTERFACE;
    HRESULT deviceResult = E_NOINTERFACE;

    void open(IAudioClient& audio) {
        LARGE_INTEGER frequency{};
        if (QueryPerformanceFrequency(&frequency)) {
            qpcFrequency = frequency.QuadPart;
        }
        service = audio.GetService(IID_PPV_ARGS(&stream));
        if (service == S_OK && stream) {
            frequencyResult = stream->GetFrequency(&streamFrequency);
            characteristicsResult = stream->GetCharacteristics(&characteristics);
            deviceResult = stream.As(&device);
        }
    }

    void describe(const char* role, UINT32 rate, UINT32 blockAlign) const {
        std::printf("{\"event\":\"clock_setup\",\"stream\":\"%s\",\"mode\":\"shared\","
                    "\"endpoint_index\":0,\"mix_sample_rate\":%u,\"mix_block_align\":%u,"
                    "\"service_hresult\":%ld,\"frequency_hresult\":%ld,\"stream_frequency\":%llu,"
                    "\"characteristics_hresult\":%ld,\"characteristics\":%lu,"
                    "\"device_clock_hresult\":%ld,\"qpc_frequency\":%lld}\n",
                    role, rate, blockAlign, service, frequencyResult, streamFrequency,
                    characteristicsResult, characteristics, deviceResult, qpcFrequency);
    }

    void observe(const char* role, unsigned long long packets) const {
        if (stream) {
            UINT64 position = 0;
            UINT64 timestamp = 0;
            const auto before = query_qpc();
            const auto status = stream->GetPosition(&position, &timestamp);
            const auto after = query_qpc();
            publish(role, "stream", packets, before, after, status, position, timestamp);
        }
        if (device) {
            UINT64 position = 0;
            UINT64 timestamp = 0;
            const auto before = query_qpc();
            const auto status = device->GetDevicePosition(&position, &timestamp);
            const auto after = query_qpc();
            publish(role, "device_frames", packets, before, after, status, position, timestamp);
        }
    }

    void publish(const char* role, const char* basis, unsigned long long packets,
                 long long before, long long after, HRESULT status,
                 UINT64 position, UINT64 timestamp) const {
        std::printf("{\"event\":\"clock_anchor\",\"stream\":\"%s\",\"basis\":\"%s\","
                    "\"endpoint_index\":0,\"packets_drained\":%llu,\"qpc_before\":%lld,"
                    "\"qpc_after\":%lld,\"hresult\":%ld,\"position\":%llu,\"audio_qpc_100ns\":%llu}\n",
                    role, basis, packets, before, after, status, position, timestamp);
    }
};

struct Endpoint {
    // Close the notification handle only after the WASAPI client is released.
    std::unique_ptr<void, decltype(&CloseHandle)> packetEvent{nullptr, CloseHandle};
    ComPtr<IAudioClient> client;
    ComPtr<IAudioCaptureClient> capture;
    ComPtr<IAudioClient> silentClient;
    ComPtr<IAudioRenderClient> silentRender;
    UINT32 silentFrames{};
    std::vector<std::array<Bin, 5>> channels;
    UINT32 framesPerWindow{};
    UINT32 sampleRate{};
    UINT32 blockAlign{};
    std::vector<BYTE> packetCopy;
    ClockProbe captureClock;
    ClockProbe silentClock;
    ULONGLONG lastAnchor{};
    unsigned long long packetsDrained{};
    UINT64 nextPosition{};
    UINT32 windowFrames{};
    UINT32 bytesPerSample{};
    unsigned long long totalFrames{};
    unsigned long long windows{};
    unsigned long long toneWindows{};
    unsigned long long discontinuities{};
    double peakTone{};
    bool floatingPoint{};
    bool causal{};
    double toneThreshold{0.02};

    void initialize(IMMDevice& device, unsigned long frequency, bool pinned, bool clockAnchors) {
        check(device.Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                              reinterpret_cast<void**>(client.GetAddressOf())), "activate endpoint");
        WAVEFORMATEX* rawFormat = nullptr;
        check(client->GetMixFormat(&rawFormat), "get endpoint mix format");
        const std::unique_ptr<WAVEFORMATEX, decltype(&CoTaskMemFree)> format(rawFormat, CoTaskMemFree);
        configure(*format, frequency, pinned, false);
        if (pinned) {
            initializeSilent(device, *format, clockAnchors);
        }
    }

    void configure(const WAVEFORMATEX& mixFormat, unsigned long frequency,
                   bool eventDriven, bool processLoopback) {
        const auto* format = &mixFormat;
        const bool extended = format->wFormatTag == WAVE_FORMAT_EXTENSIBLE;
        if (extended && format->cbSize < sizeof(WAVEFORMATEXTENSIBLE) - sizeof(WAVEFORMATEX)) {
            throw std::runtime_error("invalid extensible audio format");
        }
        const auto* ext = reinterpret_cast<const WAVEFORMATEXTENSIBLE*>(format);
        floatingPoint = format->wFormatTag == WAVE_FORMAT_IEEE_FLOAT
                     || (extended && ext->SubFormat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
        const bool pcm = format->wFormatTag == WAVE_FORMAT_PCM
                      || (extended && ext->SubFormat == KSDATAFORMAT_SUBTYPE_PCM);
        const auto bits = format->wBitsPerSample;
        if (!(floatingPoint && bits == 32) && !(pcm && (bits == 16 || bits == 24 || bits == 32))) {
            throw std::runtime_error("unsupported endpoint sample format");
        }
        bytesPerSample = bits / 8;
        if (!format->nChannels || format->nBlockAlign != format->nChannels * bytesPerSample
            || format->nSamplesPerSec <= 2 * (frequency + 100)) {
            throw std::runtime_error("unsupported endpoint channel layout or sample rate");
        }
        sampleRate = format->nSamplesPerSec;
        blockAlign = format->nBlockAlign;
        framesPerWindow = sampleRate / 50;
        channels.resize(format->nChannels);
        for (auto& bins : channels) {
            for (size_t i = 0; i < bins.size(); ++i) {
                const auto binFrequency = i < 3 ? frequency - 100 + 100 * i : markerHz[i - 3];
                bins[i].coefficient = 2 * std::cos(2 * std::numbers::pi * binFrequency
                                                   / format->nSamplesPerSec);
            }
        }
        DWORD captureFlags = AUDCLNT_STREAMFLAGS_LOOPBACK;
        if (eventDriven) {
            packetEvent.reset(CreateEventW(nullptr, FALSE, FALSE, nullptr));
            if (!packetEvent) throw std::runtime_error("create loopback packet event");
            captureFlags |= AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        }
        if (processLoopback) captureFlags |= AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM;
        check(client->Initialize(AUDCLNT_SHAREMODE_SHARED, captureFlags,
                                 eventDriven ? 0 : 1000000, 0, format, nullptr),
              "initialize loopback");
        if (eventDriven) {
            check(client->SetEventHandle(packetEvent.get()), "register loopback packet event");
        }
        UINT32 maximumFrames = 0;
        check(client->GetBufferSize(&maximumFrames), "get capture buffer size");
        const auto bufferBytes = static_cast<UINT64>(maximumFrames) * blockAlign;
        if (!bufferBytes || bufferBytes > 16 * 1024 * 1024)
            throw std::runtime_error("invalid recorder buffer capacity");
        packetCopy.resize(static_cast<size_t>(bufferBytes));
        check(client->GetService(IID_PPV_ARGS(&capture)), "get loopback capture client");
    }

    void initializeSilent(IMMDevice& device, const WAVEFORMATEX& format, bool clockAnchors) {
        check(device.Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                              reinterpret_cast<void**>(silentClient.GetAddressOf())),
              "activate owned silent coverage stream");
        check(silentClient->Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1000000, 0,
                                      &format, nullptr), "initialize silent coverage stream");
        check(silentClient->GetService(IID_PPV_ARGS(&silentRender)), "get silent render client");
        check(silentClient->GetBufferSize(&silentFrames), "get silent render buffer size");
        fillSilence();
        if (clockAnchors) {
            captureClock.open(*client.Get());
            silentClock.open(*silentClient.Get());
        }
    }

    void describeClocks() const {
        captureClock.describe("loopback_capture", sampleRate, blockAlign);
        silentClock.describe("silent_renderer", sampleRate, blockAlign);
    }

    void observeClocks() {
        lastAnchor = GetTickCount64();
        mark(capture_clock);
        captureClock.observe("loopback_capture", packetsDrained);
        mark(renderer_clock);
        silentClock.observe("silent_renderer", packetsDrained);
    }

    void fillSilence() {
        if (!silentClient) {
            return;
        }
        mark(silent_fill);
        UINT32 padding = 0;
        check(silentClient->GetCurrentPadding(&padding), "get silent render padding");
        if (padding > silentFrames) {
            throw std::runtime_error("invalid silent render buffer padding");
        }
        const auto available = silentFrames - padding;
        if (available) {
            BYTE* data = nullptr;
            check(silentRender->GetBuffer(available, &data), "get silent render buffer");
            check(silentRender->ReleaseBuffer(available, AUDCLNT_BUFFERFLAGS_SILENT),
                  "submit silent render frames");
        }
    }

    double sample(const BYTE* data) const {
        if (floatingPoint) {
            float value;
            std::memcpy(&value, data, sizeof(value));
            if (causal && !std::isfinite(value))
                throw std::runtime_error("non-finite sample in causal capture");
            return std::isfinite(value) ? value : 0.0;
        }
        // PCM valid bits are left-aligned within their sample container.
        std::uint32_t bits = 0;
        std::memcpy(reinterpret_cast<BYTE*>(&bits) + 4 - bytesPerSample, data, bytesPerSample);
        std::int32_t value;
        std::memcpy(&value, &bits, sizeof(value));
        return value / 2147483648.0;
    }

    void resetWindow() {
        for (auto& bins : channels) {
            for (auto& bin : bins) {
                bin.previous = 0;
                bin.prior = 0;
            }
        }
        windowFrames = 0;
    }

    void record(const BYTE* data, UINT32 frames, DWORD flags, UINT64 position) {
        const bool discontinuity = (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) != 0;
        if (discontinuity) {
            ++discontinuities;
        }
        if (discontinuity || (causal && totalFrames && position != nextPosition)) {
            resetWindow();
        }
        nextPosition = position + frames;
        const bool silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0;
        totalFrames += frames;
        for (UINT32 frame = 0; frame < frames; ++frame) {
            for (auto& bins : channels) {
                const double value = silent ? 0.0 : sample(data);
                for (size_t i = 0; i < (causal ? bins.size() : 3); ++i) {
                    bins[i].add(value);
                }
                if (!silent) {
                    data += bytesPerSample;
                }
            }
            if (++windowFrames == framesPerWindow) {
                bool detected = false;
                unsigned marker = 0;
                for (const auto& bins : channels) {
                    const auto tone = bins[1].amplitude(windowFrames);
                    const auto neighbor = std::max(bins[0].amplitude(windowFrames),
                                                   bins[2].amplitude(windowFrames));
                    detected |= tone >= toneThreshold && tone >= 4 * neighbor;
                    peakTone = std::max(peakTone, tone);
                    if (causal) {
                        const auto a = bins[3].amplitude(windowFrames);
                        const auto b = bins[4].amplitude(windowFrames);
                        if (a >= 0.04 && a >= 6 * b) marker |= 1;
                        if (b >= 0.04 && b >= 6 * a) marker |= 2;
                    }
                }
                if (causal) {
                    const auto end = position + frame + 1;
                    std::printf("{\"event\":\"sample_window\",\"first_frame\":%llu,"
                                "\"end_frame\":%llu,\"marker\":%u,\"tone\":%s}\n",
                                end - windowFrames, end, marker, detected ? "true" : "false");
                }
                toneWindows += detected;
                ++windows;
                resetWindow();
            }
        }
    }

    void waitForPacket() const {
        // A bounded timeout also services the independent silent renderer.
        const DWORD result = WaitForSingleObject(packetEvent.get(), 10);
        if (result != WAIT_OBJECT_0 && result != WAIT_TIMEOUT) {
            throw std::runtime_error("wait for loopback packet event");
        }
    }

    void drain(bool traceCoverage, bool clockAnchors) {
        fillSilence();
        if (clockAnchors && elapsed(lastAnchor) >= 25) {
            observeClocks();
        }
        UINT32 pending = 0;
        mark(capture_poll);
        check(capture->GetNextPacketSize(&pending), "get loopback packet size");
        // Bound work per endpoint so the other endpoints get polled even under load.
        for (unsigned packets = 0; pending && packets < 32; ++packets) {
            BYTE* data = nullptr;
            UINT32 frames = 0;
            DWORD flags = 0;
            UINT64 position = 0;
            UINT64 qpc100ns = 0;
            mark(capture_read);
            const auto before = traceCoverage ? query_qpc() : 0;
            const auto status = capture->GetBuffer(&data, &frames, &flags,
                                                   traceCoverage ? &position : nullptr,
                                                   traceCoverage ? &qpc100ns : nullptr);
            const auto after = traceCoverage ? query_qpc() : 0;
            if (status == AUDCLNT_S_BUFFER_EMPTY) {
                // No packet was acquired. Poll again on the next iteration.
                break;
            }
            check(status, "read loopback packet");
            if (status != S_OK) throw std::runtime_error("unexpected loopback success status");
            const bool silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0;
            const auto bytes = static_cast<UINT64>(frames) * blockAlign;
            if (!frames || bytes > packetCopy.size() || (!silent && !data)
                || (traceCoverage && position > UINT64_MAX - frames)) {
                mark(capture_release);
                check(capture->ReleaseBuffer(0), "release unread malformed packet");
                throw std::runtime_error("invalid loopback buffer shape");
            }
            if (!silent) {
                mark(capture_copy);
                std::memcpy(packetCopy.data(), data, static_cast<size_t>(bytes));
            }
            mark(capture_release);
            check(capture->ReleaseBuffer(frames), "release loopback packet");
            if (traceCoverage) {
                mark(packet_output);
                std::printf("{\"event\":\"packet\",\"position\":%llu,\"qpc_100ns\":%llu,"
                            "\"frames\":%u,\"sample_rate\":%u,\"flags\":%lu,"
                            "\"dequeue_qpc_before\":%lld,\"dequeue_qpc_after\":%lld,"
                            "\"timestamp_valid\":%s,\"discontinuity\":%s}\n",
                            position, qpc100ns, frames, sampleRate, flags, before, after,
                            (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) ? "false" : "true",
                            (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) ? "true" : "false");
                ++packetsDrained;
            }
            mark(analyze);
            record(packetCopy.data(), frames, flags, position);
            mark(capture_poll);
            check(capture->GetNextPacketSize(&pending), "get loopback packet size");
        }
    }
};

static ComPtr<IMMDeviceCollection> renderEndpoints() {
    ComPtr<IMMDeviceEnumerator> enumerator;
    check(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                           IID_PPV_ARGS(&enumerator)), "create endpoint enumerator");
    ComPtr<IMMDeviceCollection> collection;
    check(enumerator->EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE, &collection),
          "enumerate render endpoints");
    return collection;
}

static void requireEndpoint(IMMDevice& endpoint, const wchar_t* expected) {
    LPWSTR id = nullptr;
    check(endpoint.GetId(&id), "read render endpoint identity");
    const bool matches = id && std::wcscmp(id, expected) == 0;
    CoTaskMemFree(id);
    if (!matches) throw std::runtime_error("active render endpoint differs from the approved route");
}

static void writeMarker(const wchar_t* route, const wchar_t* sequence) {
    const std::wstring_view code(sequence);
    if (code != L"pre" && code != L"post") throw std::runtime_error("invalid marker sequence");
    Apartment apartment;
    const auto collection = renderEndpoints();
    UINT count = 0;
    check(collection->GetCount(&count), "count marker render endpoints");
    if (count != 1) throw std::runtime_error("marker requires a sole active render endpoint");
    ComPtr<IMMDevice> endpoint;
    check(collection->Item(0, &endpoint), "get marker render endpoint");
    requireEndpoint(*endpoint.Get(), route);
    ComPtr<IAudioClient> client;
    check(endpoint->Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                             reinterpret_cast<void**>(client.GetAddressOf())), "activate marker writer");
    WAVEFORMATEX* raw = nullptr;
    check(client->GetMixFormat(&raw), "get marker mix format");
    const std::unique_ptr<WAVEFORMATEX, decltype(&CoTaskMemFree)> format(raw, CoTaskMemFree);
    const auto extended = reinterpret_cast<const WAVEFORMATEXTENSIBLE*>(format.get());
    const bool floating = format->wFormatTag == WAVE_FORMAT_IEEE_FLOAT
        || (format->wFormatTag == WAVE_FORMAT_EXTENSIBLE
            && format->cbSize >= sizeof(WAVEFORMATEXTENSIBLE) - sizeof(WAVEFORMATEX)
            && extended->SubFormat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
    const auto rate = format->nSamplesPerSec;
    if (!floating || format->wBitsPerSample != 32 || !format->nChannels
        || format->nBlockAlign != format->nChannels * sizeof(float)
        || rate < 8000 || rate > 192000 || rate % 50)
        throw std::runtime_error("marker writer requires an aligned float mix format");
    check(client->Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1000000, 0,
                             format.get(), nullptr), "initialize endpoint marker writer");
    ComPtr<IAudioRenderClient> renderer;
    check(client->GetService(IID_PPV_ARGS(&renderer)), "get endpoint marker renderer");
    UINT32 capacity = 0;
    check(client->GetBufferSize(&capacity), "get endpoint marker capacity");
    if (!capacity) throw std::runtime_error("empty marker buffer");
    // A silent lead, three 100 ms symbols, and a 60 ms silent tail.
    const UINT32 symbol = rate / 10;
    const UINT32 fade = rate / 500;
    const UINT32 total = 4 * symbol + 3 * (rate / 50);
    const auto began = GetTickCount64();
    bool started = false;
    for (UINT32 submitted = 0;;) {
        if (elapsed(began) >= 2000) throw std::runtime_error("endpoint marker timed out");
        UINT32 padding = 0;
        check(client->GetCurrentPadding(&padding), "get marker render padding");
        if (padding > capacity) throw std::runtime_error("invalid marker render padding");
        if (submitted == total && !padding) break;
        const auto frames = std::min(total - submitted, capacity - padding);
        if (frames) {
            BYTE* data = nullptr;
            check(renderer->GetBuffer(frames, &data), "get marker render buffer");
            for (UINT32 i = 0; i < frames; ++i) {
                const auto frame = submitted + i;
                const auto section = frame / symbol;
                const auto offset = frame % symbol;
                const auto hz = markerHz[((code == L"post") + section + 1) % 2];
                const auto edge = std::min({fade, offset, symbol - 1 - offset});
                const float sample = section >= 1 && section <= 3
                    ? static_cast<float>(0.20 * edge / fade
                        * std::sin(2 * std::numbers::pi * hz * offset / rate))
                    : 0.0f;
                for (UINT16 channel = 0; channel < format->nChannels; ++channel) {
                    std::memcpy(data, &sample, sizeof(sample));
                    data += sizeof(sample);
                }
            }
            check(renderer->ReleaseBuffer(frames, 0), "submit endpoint marker frames");
            submitted += frames;
            if (!started) {
                check(client->Start(), "start marker playback");
                started = true;
            }
        }
        Sleep(2);
    }
    check(client->Stop(), "stop marker playback");
}

class ProcessActivation final : public Microsoft::WRL::RuntimeClass<
    Microsoft::WRL::RuntimeClassFlags<Microsoft::WRL::ClassicCom>,
    Microsoft::WRL::FtmBase, IActivateAudioInterfaceCompletionHandler> {
public:
    std::unique_ptr<void, decltype(&CloseHandle)> ready{CreateEventW(nullptr, FALSE, FALSE, nullptr), CloseHandle};
    ComPtr<IAudioClient> client;
    HRESULT status = E_PENDING;

    HRESULT STDMETHODCALLTYPE ActivateCompleted(IActivateAudioInterfaceAsyncOperation* operation) override {
        HRESULT activation = E_PENDING;
        ComPtr<IUnknown> unknown;
        status = operation->GetActivateResult(&activation, &unknown);
        if (SUCCEEDED(status)) status = activation;
        if (SUCCEEDED(status)) status = unknown ? unknown.As(&client) : E_UNEXPECTED;
        SetEvent(ready.get());
        return S_OK;
    }
};

static void requireSiblingFixture(DWORD pid, HANDLE process, UINT64 birth) {
    if (process_birth(process, "read process loopback target birth") != birth
        || WaitForSingleObject(process, 0) != WAIT_TIMEOUT)
        throw std::runtime_error("process loopback target is not the exact live fixture");
    wchar_t path[32768]{};
    DWORD length = static_cast<DWORD>(std::size(path));
    if (!QueryFullProcessImageNameW(process, 0, path, &length))
        throw std::runtime_error("read process loopback target image");
    const std::wstring_view image(path, length);
    if (!image.ends_with(L"\\BackstageWin32Fixture.exe"))
        throw std::runtime_error("process loopback target image is not the fixture");
    const HANDLE raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
    if (raw == INVALID_HANDLE_VALUE) throw std::runtime_error("snapshot process loopback target ownership");
    const std::unique_ptr<void, decltype(&CloseHandle)> snapshot(raw, CloseHandle);
    PROCESSENTRY32W entry{};
    entry.dwSize = sizeof(entry);
    DWORD fixtureParent = 0;
    DWORD recorderParent = 0;
    if (!Process32FirstW(snapshot.get(), &entry)) throw std::runtime_error("read process snapshot");
    do {
        if (entry.th32ProcessID == pid) fixtureParent = entry.th32ParentProcessID;
        if (entry.th32ProcessID == GetCurrentProcessId()) recorderParent = entry.th32ParentProcessID;
    } while (Process32NextW(snapshot.get(), &entry));
    if (!recorderParent || recorderParent != fixtureParent)
        throw std::runtime_error("process loopback target must share the test controller");
}

static void processLoopback(const wchar_t* route, const wchar_t* pidText, const wchar_t* birthText) {
    const auto pid = number(pidText, 1, MAXDWORD);
    wchar_t* end = nullptr;
    errno = 0;
    const auto birth = std::wcstoull(birthText, &end, 10);
    if (errno || !birth || *end || *birthText < L'0' || *birthText > L'9')
        throw std::runtime_error("invalid process loopback target birth");
    const std::unique_ptr<void, decltype(&CloseHandle)> process(
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE, FALSE, pid), CloseHandle);
    if (!process) throw std::runtime_error("open process loopback target");
    requireSiblingFixture(pid, process.get(), birth);
    Apartment apartment;
    const auto collection = renderEndpoints();
    UINT count = 0;
    check(collection->GetCount(&count), "count restricted process loopback endpoints");
    if (count != 1) throw std::runtime_error("process loopback trial requires a sole active endpoint");
    ComPtr<IMMDevice> endpoint;
    check(collection->Item(0, &endpoint), "get restricted process loopback endpoint");
    requireEndpoint(*endpoint.Get(), route);

    // The virtual process capture includes the fixture tree, not the
    // endpoint marker writers, which are siblings under the controller.
    AUDIOCLIENT_ACTIVATION_PARAMS parameters{};
    parameters.ActivationType = AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK;
    parameters.ProcessLoopbackParams.TargetProcessId = pid;
    parameters.ProcessLoopbackParams.ProcessLoopbackMode = PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE;
    PROPVARIANT property{};
    property.vt = VT_BLOB;
    property.blob.cbSize = sizeof(parameters);
    property.blob.pBlobData = reinterpret_cast<BYTE*>(&parameters);
    auto activation = Microsoft::WRL::Make<ProcessActivation>();
    if (!activation || !activation->ready) throw std::runtime_error("create process loopback activation");
    ComPtr<IActivateAudioInterfaceAsyncOperation> operation;
    check(ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, __uuidof(IAudioClient),
                                      &property, activation.Get(), &operation),
          "request process loopback activation");
    if (WaitForSingleObject(activation->ready.get(), 2000) != WAIT_OBJECT_0)
        throw std::runtime_error("process loopback activation timed out");
    check(activation->status, "complete process loopback activation");
    Endpoint reader;
    reader.client = activation->client;
    // Float capture is required to retain signals below 16-bit resolution.
    WAVEFORMATEX format{WAVE_FORMAT_IEEE_FLOAT, 2, 48000, 384000, 8, 32, 0};
    reader.toneThreshold = 0.0000001;
    reader.configure(format, 440, true, true);
    check(reader.client->Start(), "start process loopback");
    const auto start = GetTickCount64();
    std::printf("{\"event\":\"process_ready\",\"pid\":%lu,\"birth\":%llu,"
                "\"sample_rate\":48000,\"started_qpc\":%lld}\n", pid, birth, timestamp());
    std::fflush(stdout);
    while (elapsed(start) < 6500) {
        reader.drain(true, false);
        std::fflush(stdout);
        reader.waitForPacket();
    }
    reader.drain(true, false);
    check(reader.client->Stop(), "stop process loopback");
    requireSiblingFixture(pid, process.get(), birth);
    std::printf("{\"event\":\"process_capture\",\"pid\":%lu,\"sample_frames\":%llu,"
                "\"windows\":%llu,\"tone_windows\":%llu,\"discontinuities\":%llu,"
                "\"peak_tone\":%.12g,\"observed_until_qpc\":%lld}\n",
                pid, reader.totalFrames, reader.windows, reader.toneWindows, reader.discontinuities,
                reader.peakTone, timestamp());
    std::puts("{\"event\":\"done\"}");
}

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc == 5 && std::wcscmp(argv[1], L"--e11-process-loopback") == 0) {
            processLoopback(argv[2], argv[3], argv[4]);
            return 0;
        }
        if (argc == 4 && std::wcscmp(argv[1], L"--e11-marker") == 0) {
            writeMarker(argv[2], argv[3]);
            return 0;
        }
        const bool pinned = argc >= 4;
        const bool clockAnchors = argc == 5 && std::wcscmp(argv[4], L"--clock-anchors") == 0;
        const bool causal = argc == 5 && std::wcscmp(argv[4], L"--causal") == 0;
        if (argc < 3 || (argc > 4 && !clockAnchors && !causal)) {
            throw std::runtime_error("usage: audio SECONDS FIXTURE_TONE_HZ [SOLE_RENDER_ENDPOINT_ID [--clock-anchors|--causal]]");
        }
        if (pinned && std::setvbuf(stdout, nullptr, _IOFBF, 8192) != 0) {
            throw std::runtime_error("could not buffer initial E11 clock evidence");
        }
        if (pinned) {
            recorderThread = GetCurrentThreadId();
            recorderImage = GetModuleHandleW(nullptr);
            SetUnhandledExceptionFilter(logUnhandled);
        }
        const auto duration = number(argv[1], 1, 600) * 1000;
        const auto frequency = number(argv[2], 300, 8000);
        Apartment apartment;
        const auto collection = renderEndpoints();
        UINT count = 0;
        check(collection->GetCount(&count), "count render endpoints");
        if (!count) {
            throw std::runtime_error("no active render endpoints");
        }
        if (pinned && count != 1) {
            throw std::runtime_error("the approved render endpoint is not the sole active endpoint");
        }
        std::vector<Endpoint> endpoints(count);
        for (UINT index = 0; index < count; ++index) {
            ComPtr<IMMDevice> device;
            check(collection->Item(index, &device), "get render endpoint");
            if (pinned) requireEndpoint(*device.Get(), argv[3]);
            endpoints[index].causal = causal;
            endpoints[index].initialize(*device.Get(), frequency, pinned, clockAnchors);
        }
        CausalRecorderScheduling scheduling(causal);
        for (auto& endpoint : endpoints) {
            mark(capture_start);
            check(endpoint.client->Start(), "start loopback");
            if (endpoint.silentClient) {
                mark(silent_start);
                check(endpoint.silentClient->Start(), "start owned silent coverage stream");
                const auto primed = GetTickCount64();
                UINT32 pending = 0;
                do {
                    endpoint.fillSilence();
                    mark(capture_poll);
                    check(endpoint.capture->GetNextPacketSize(&pending), "prime loopback capture");
                    if (!pending) {
                        if (elapsed(primed) >= 1000) {
                            throw std::runtime_error("no loopback packets from the silent coverage stream");
                        }
                        endpoint.waitForPacket();
                    }
                } while (!pending);
            }
        }

        const auto start = GetTickCount64();
        if (causal) {
            std::printf("{\"event\":\"ready\",\"endpoints\":%u,\"tone_hz\":%lu,"
                        "\"mmcss_task\":\"Audio\",\"mmcss_index\":%lu,\"thread_id\":%lu}\n",
                        count, frequency, scheduling.index, GetCurrentThreadId());
        } else {
            std::printf("{\"event\":\"ready\",\"endpoints\":%u,\"tone_hz\":%lu}\n", count, frequency);
        }
        if (clockAnchors) {
            endpoints[0].describeClocks();
            endpoints[0].observeClocks();
        }
        std::fflush(stdout);
        while (elapsed(start) < duration) {
            for (auto& endpoint : endpoints) {
                endpoint.drain(pinned, clockAnchors);
            }
            if (pinned) {
                std::fflush(stdout);
                endpoints[0].waitForPacket();
            } else {
                Sleep(5);
            }
        }
        for (UINT index = 0; index < count; ++index) {
            auto& endpoint = endpoints[index];
            endpoint.drain(pinned, clockAnchors);
            mark(capture_stop);
            check(endpoint.client->Stop(), "stop loopback");
            if (endpoint.silentClient) {
                mark(renderer_stop);
                check(endpoint.silentClient->Stop(), "stop the owned silent coverage stream");
            }
            mark(output_finish);
            std::printf("{\"event\":\"endpoint\",\"index\":%u,\"sample_frames\":%llu,"
                        "\"windows\":%llu,\"tone_windows\":%llu,\"discontinuities\":%llu,"
                        "\"peak_tone\":%.6f}\n", index, endpoint.totalFrames, endpoint.windows,
                        endpoint.toneWindows, endpoint.discontinuities, endpoint.peakTone);
        }
        if (!scheduling.revert()) throw std::runtime_error("revert causal recorder MMCSS registration");
        std::puts("{\"event\":\"done\"}");
        return 0;
    } catch (const std::exception& error) {
        std::fprintf(stderr, "audio recorder: %s\n", error.what());
        return 1;
    }
}
