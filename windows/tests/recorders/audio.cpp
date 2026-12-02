#include "common.h"

#include <mmdeviceapi.h>
#include <audioclient.h>
#include <ks.h>
#include <ksmedia.h>
#include <wrl/client.h>
#include <algorithm>
#include <array>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <memory>
#include <numbers>
#include <vector>

using Microsoft::WRL::ComPtr;

struct Apartment {
    Apartment() {
        check(CoInitializeEx(nullptr, COINIT_MULTITHREADED), "initialize COM");
    }

    ~Apartment() {
        CoUninitialize();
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

struct Endpoint {
    ComPtr<IAudioClient> client;
    ComPtr<IAudioCaptureClient> capture;
    ComPtr<IAudioClient> silentClient;
    ComPtr<IAudioRenderClient> silentRender;
    UINT32 silentFrames{};
    std::vector<std::array<Bin, 3>> channels;
    UINT32 framesPerWindow{};
    UINT32 sampleRate{};
    UINT32 windowFrames{};
    UINT32 bytesPerSample{};
    unsigned long long totalFrames{};
    unsigned long long windows{};
    unsigned long long toneWindows{};
    unsigned long long discontinuities{};
    double peakTone{};
    bool floatingPoint{};

    void initialize(IMMDevice& device, unsigned long frequency, bool traceCoverage) {
        check(device.Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                              reinterpret_cast<void**>(client.GetAddressOf())), "activate endpoint");
        WAVEFORMATEX* rawFormat = nullptr;
        check(client->GetMixFormat(&rawFormat), "get endpoint mix format");
        const std::unique_ptr<WAVEFORMATEX, decltype(&CoTaskMemFree)> format(rawFormat, CoTaskMemFree);
        const bool extended = format->wFormatTag == WAVE_FORMAT_EXTENSIBLE;
        if (extended && format->cbSize < sizeof(WAVEFORMATEXTENSIBLE) - sizeof(WAVEFORMATEX)) {
            throw std::runtime_error("invalid extensible audio format");
        }
        const auto* ext = reinterpret_cast<const WAVEFORMATEXTENSIBLE*>(format.get());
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
        framesPerWindow = sampleRate / 50;
        channels.resize(format->nChannels);
        for (auto& bins : channels) {
            for (size_t i = 0; i < bins.size(); ++i) {
                const auto binFrequency = frequency - 100 + 100 * i;
                bins[i].coefficient = 2 * std::cos(2 * std::numbers::pi * binFrequency
                                                   / format->nSamplesPerSec);
            }
        }
        check(client->Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
                                 1000000, 0, format.get(), nullptr), "initialize loopback");
        check(client->GetService(IID_PPV_ARGS(&capture)), "get loopback capture client");
        if (traceCoverage) {
            check(device.Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                                  reinterpret_cast<void**>(silentClient.GetAddressOf())),
                  "activate owned silent coverage stream");
            check(silentClient->Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1000000, 0,
                                          format.get(), nullptr), "initialize silent coverage stream");
            check(silentClient->GetService(IID_PPV_ARGS(&silentRender)), "get silent render client");
            check(silentClient->GetBufferSize(&silentFrames), "get silent render buffer size");
            fillSilence();
        }
    }

    void fillSilence() {
        if (!silentClient) {
            return;
        }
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

    void record(const BYTE* data, UINT32 frames, DWORD flags) {
        if (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) {
            ++discontinuities;
            resetWindow();
        }
        const bool silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT) != 0;
        totalFrames += frames;
        for (UINT32 frame = 0; frame < frames; ++frame) {
            for (auto& bins : channels) {
                const double value = silent ? 0.0 : sample(data);
                for (auto& bin : bins) {
                    bin.add(value);
                }
                if (!silent) {
                    data += bytesPerSample;
                }
            }
            if (++windowFrames == framesPerWindow) {
                bool detected = false;
                for (const auto& bins : channels) {
                    const auto tone = bins[1].amplitude(windowFrames);
                    const auto neighbor = std::max(bins[0].amplitude(windowFrames),
                                                   bins[2].amplitude(windowFrames));
                    detected |= tone >= 0.02 && tone >= 4 * neighbor;
                    peakTone = std::max(peakTone, tone);
                }
                toneWindows += detected;
                ++windows;
                resetWindow();
            }
        }
    }

    void drain(bool traceCoverage) {
        fillSilence();
        UINT32 pending = 0;
        check(capture->GetNextPacketSize(&pending), "get loopback packet size");
        // Bound work per endpoint so the other endpoints get polled even under load.
        for (unsigned packets = 0; pending && packets < 32; ++packets) {
            BYTE* data = nullptr;
            UINT32 frames = 0;
            DWORD flags = 0;
            UINT64 position = 0;
            UINT64 qpc100ns = 0;
            check(capture->GetBuffer(&data, &frames, &flags,
                                     traceCoverage ? &position : nullptr,
                                     traceCoverage ? &qpc100ns : nullptr), "read loopback packet");
            record(data, frames, flags);
            check(capture->ReleaseBuffer(frames), "release loopback packet");
            if (traceCoverage) {
                std::printf("{\"event\":\"packet\",\"position\":%llu,\"qpc_100ns\":%llu,"
                            "\"frames\":%u,\"sample_rate\":%u,\"timestamp_valid\":%s,"
                            "\"discontinuity\":%s}\n",
                            position, qpc100ns, frames, sampleRate,
                            (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR) ? "false" : "true",
                            (flags & AUDCLNT_BUFFERFLAGS_DATA_DISCONTINUITY) ? "true" : "false");
            }
            check(capture->GetNextPacketSize(&pending), "get loopback packet size");
        }
    }
};

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc < 3 || argc > 4) {
            throw std::runtime_error("usage: audio SECONDS FIXTURE_TONE_HZ [SOLE_RENDER_ENDPOINT_ID]");
        }
        const auto duration = number(argv[1], 1, 600) * 1000;
        const auto frequency = number(argv[2], 300, 8000);
        Apartment apartment;
        ComPtr<IMMDeviceEnumerator> enumerator;
        check(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                               IID_PPV_ARGS(&enumerator)), "create endpoint enumerator");
        ComPtr<IMMDeviceCollection> collection;
        check(enumerator->EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE, &collection),
              "enumerate render endpoints");
        UINT count = 0;
        check(collection->GetCount(&count), "count render endpoints");
        if (!count) {
            throw std::runtime_error("no active render endpoints");
        }
        if (argc == 4 && count != 1) {
            throw std::runtime_error("the approved render endpoint is not the sole active endpoint");
        }
        std::vector<Endpoint> endpoints(count);
        for (UINT index = 0; index < count; ++index) {
            ComPtr<IMMDevice> device;
            check(collection->Item(index, &device), "get render endpoint");
            if (argc == 4) {
                LPWSTR id = nullptr;
                check(device->GetId(&id), "read render endpoint identity");
                const bool matches = id && std::wcscmp(id, argv[3]) == 0;
                CoTaskMemFree(id);
                if (!matches) {
                    throw std::runtime_error("active render endpoint identity differs from the approved route");
                }
            }
            endpoints[index].initialize(*device.Get(), frequency, argc == 4);
        }
        for (auto& endpoint : endpoints) {
            check(endpoint.client->Start(), "start loopback");
            if (endpoint.silentClient) {
                check(endpoint.silentClient->Start(), "start owned silent coverage stream");
                const auto primed = GetTickCount64();
                UINT32 pending = 0;
                do {
                    endpoint.fillSilence();
                    check(endpoint.capture->GetNextPacketSize(&pending), "prime loopback capture");
                    if (!pending) {
                        if (elapsed(primed) >= 1000) {
                            throw std::runtime_error("no loopback packets from the silent coverage stream");
                        }
                        Sleep(5);
                    }
                } while (!pending);
            }
        }

        const auto start = GetTickCount64();
        std::printf("{\"event\":\"ready\",\"endpoints\":%u,\"tone_hz\":%lu}\n", count, frequency);
        std::fflush(stdout);
        while (elapsed(start) < duration) {
            for (auto& endpoint : endpoints) {
                endpoint.drain(argc == 4);
            }
            Sleep(5);
        }
        for (UINT index = 0; index < count; ++index) {
            auto& endpoint = endpoints[index];
            endpoint.drain(argc == 4);
            check(endpoint.client->Stop(), "stop loopback");
            if (endpoint.silentClient) {
                check(endpoint.silentClient->Stop(), "stop the owned silent coverage stream");
            }
            std::printf("{\"event\":\"endpoint\",\"index\":%u,\"sample_frames\":%llu,"
                        "\"windows\":%llu,\"tone_windows\":%llu,\"discontinuities\":%llu,"
                        "\"peak_tone\":%.6f}\n", index, endpoint.totalFrames, endpoint.windows,
                        endpoint.toneWindows, endpoint.discontinuities, endpoint.peakTone);
        }
        std::puts("{\"event\":\"done\"}");
        return 0;
    } catch (const std::exception& error) {
        std::fprintf(stderr, "audio recorder: %s\n", error.what());
        return 1;
    }
}
