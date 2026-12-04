#pragma once

#include <mmdeviceapi.h>
#include <audioclient.h>
#include <ks.h>
#include <ksmedia.h>
#include <wrl/client.h>

#include <algorithm>
#include <cmath>
#include <cstdio>
#include <cstring>
#include <memory>
#include <utility>

// This renderer belongs only to the explicit E11 Win32 fixture.
class E11RenderTap {
    Microsoft::WRL::ComPtr<IAudioClient> client;
    Microsoft::WRL::ComPtr<IAudioRenderClient> render;
    Microsoft::WRL::ComPtr<IAudioClock> clock;
    UINT32 capacity = 0;
    UINT32 rate = 0;
    UINT16 channels = 0;
    UINT64 clockFrequency = 0;
    unsigned trial = 0;

    static long long qpc() {
        LARGE_INTEGER ticks{};
        return QueryPerformanceCounter(&ticks) ? ticks.QuadPart : -1;
    }

    void observeClock() const {
        UINT64 position = 0;
        UINT64 systemTime = 0;
        const auto before = qpc();
        const auto result = clock->GetPosition(&position, &systemTime);
        const auto after = qpc();
        std::printf("{\"event\":\"render_clock\",\"trial\":%u,\"position\":%llu,"
                    "\"clock_frequency\":%llu,\"audio_qpc_100ns\":%llu,\"qpc_before\":%lld,"
                    "\"qpc_after\":%lld,\"hresult\":%ld}\n",
                    trial, position, clockFrequency, systemTime, before, after, result);
    }

    static Microsoft::WRL::ComPtr<IMMDevice> exactDevice(const wchar_t* expected) {
        using Microsoft::WRL::ComPtr;
        ComPtr<IMMDeviceEnumerator> enumerator;
        ComPtr<IMMDeviceCollection> collection;
        ComPtr<IMMDevice> endpoint;
        UINT count = 0;
        if (FAILED(CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr, CLSCTX_ALL,
                                    IID_PPV_ARGS(&enumerator)))
            || FAILED(enumerator->EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE, &collection))
            || FAILED(collection->GetCount(&count)) || count != 1
            || FAILED(collection->Item(0, &endpoint))) return {};
        LPWSTR id = nullptr;
        if (FAILED(endpoint->GetId(&id))) return {};
        const std::unique_ptr<wchar_t, decltype(&CoTaskMemFree)> ownedId(id, CoTaskMemFree);
        if (!id || std::wcscmp(id, expected) != 0) return {};
        return endpoint;
    }

    bool initialize(IMMDevice& endpoint) {
        using Microsoft::WRL::ComPtr;
        ComPtr<IAudioClient> candidate;
        if (FAILED(endpoint.Activate(__uuidof(IAudioClient), CLSCTX_ALL, nullptr,
                                     reinterpret_cast<void**>(candidate.GetAddressOf())))) return false;
        WAVEFORMATEX* raw = nullptr;
        if (FAILED(candidate->GetMixFormat(&raw))) return false;
        const std::unique_ptr<WAVEFORMATEX, decltype(&CoTaskMemFree)> format(raw, CoTaskMemFree);
        const auto* extended = reinterpret_cast<const WAVEFORMATEXTENSIBLE*>(raw);
        const bool floating = raw->wFormatTag == WAVE_FORMAT_IEEE_FLOAT
            || (raw->wFormatTag == WAVE_FORMAT_EXTENSIBLE
                && raw->cbSize >= sizeof(WAVEFORMATEXTENSIBLE) - sizeof(WAVEFORMATEX)
                && extended->SubFormat == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT);
        if (!floating || raw->wBitsPerSample != 32 || !raw->nChannels || raw->nChannels > 8
            || raw->nBlockAlign != raw->nChannels * sizeof(float)
            || raw->nSamplesPerSec < 8000 || raw->nSamplesPerSec > 192000
            || raw->nSamplesPerSec % 5) return false;
        ComPtr<IAudioRenderClient> renderer;
        ComPtr<IAudioClock> rendererClock;
        if (FAILED(candidate->Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 1000000, 0, raw, nullptr))
            || FAILED(candidate->GetBufferSize(&capacity)) || !capacity
            || FAILED(candidate->GetService(IID_PPV_ARGS(&renderer)))
            || FAILED(candidate->GetService(IID_PPV_ARGS(&rendererClock)))
            || FAILED(rendererClock->GetFrequency(&clockFrequency)) || !clockFrequency) return false;
        rate = raw->nSamplesPerSec;
        channels = raw->nChannels;
        client = std::move(candidate);
        render = std::move(renderer);
        clock = std::move(rendererClock);
        return true;
    }

public:
    bool play(const wchar_t* endpointId, bool productTap) {
        if (productTap && trial >= 2) return false;
        const auto endpoint = exactDevice(endpointId);
        if (!endpoint || (!client && !initialize(*endpoint.Get()))) return false;
        ++trial;
        const UINT32 durationMs = productTap && trial == 2 ? 300 : 200;
        if (rate * durationMs % 1000) return false;
        const UINT32 total = rate * durationMs / 1000;
        const auto start = GetTickCount64();
        bool started = false;
        bool complete = false;
        UINT32 firstNonzero = UINT32_MAX;
        for (UINT32 submitted = 0; GetTickCount64() - start < 750;) {
            UINT32 padding = 0;
            if (FAILED(client->GetCurrentPadding(&padding)) || padding > capacity) break;
            if (submitted == total && !padding) {
                complete = true;
                break;
            }
            const auto frames = std::min(total - submitted, capacity - padding);
            if (frames) {
                BYTE* data = nullptr;
                if (FAILED(render->GetBuffer(frames, &data))) break;
                // Meter the values actually copied into the application render buffer.
                float peak = 0.0f;
                for (UINT32 i = 0; i < frames; ++i) {
                    const auto sample = static_cast<float>(0.10 * std::cos(
                        2 * 3.14159265358979323846 * 440 * (submitted + i) / rate));
                    if (sample != 0.0f && firstNonzero == UINT32_MAX) firstNonzero = submitted + i;
                    for (UINT16 channel = 0; channel < channels; ++channel) {
                        std::memcpy(data, &sample, sizeof(sample));
                        data += sizeof(sample);
                    }
                    peak = std::max(peak, std::abs(sample));
                }
                const auto before = qpc();
                if (FAILED(render->ReleaseBuffer(frames, 0))) break;
                const auto after = qpc();
                std::printf("{\"event\":\"render_submit\",\"trial\":%u,\"first_frame\":%u,"
                            "\"frames\":%u,\"sample_rate\":%u,\"peak\":%.9g,"
                            "\"qpc_before\":%lld,\"qpc_after\":%lld}\n",
                            trial, submitted, frames, rate, static_cast<double>(peak), before, after);
                submitted += frames;
                if (!started) {
                    observeClock();
                    const auto startBefore = qpc();
                    if (FAILED(client->Start())) break;
                    const auto startAfter = qpc();
                    std::printf("{\"event\":\"render_start\",\"trial\":%u,\"qpc_before\":%lld,"
                                "\"qpc_after\":%lld}\n", trial, startBefore, startAfter);
                    started = true;
                }
            }
            observeClock();
            Sleep(2);
        }
        if (started && FAILED(client->Stop())) complete = false;
        if (FAILED(client->Reset())) complete = false;
        std::printf("{\"event\":\"render_done\",\"trial\":%u,\"completed\":%s,"
                    "\"first_nonzero_frame\":%u}\n",
                    trial, complete ? "true" : "false", firstNonzero);
        std::fflush(stdout);
        return complete;
    }
};
