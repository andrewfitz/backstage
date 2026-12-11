#include "common.h"

#include <d3d11.h>
#include <dxgi1_2.h>
#include <wrl/client.h>
#include <array>
#include <atomic>
#include <cstdint>
#include <functional>
#include <mutex>
#include <string>
#include <thread>
#include <utility>
#include <vector>

using Microsoft::WRL::ComPtr;

struct Output {
    std::wstring name;
    ComPtr<ID3D11Device> device;
    ComPtr<ID3D11DeviceContext> context;
    ComPtr<IDXGIOutputDuplication> duplication;
};

struct Frame {
    IDXGIOutputDuplication& duplication;

    ~Frame() {
        duplication.ReleaseFrame();
    }
};

struct Staging {
    ComPtr<ID3D11Texture2D> texture;
    bool retired = false;
};

static Staging* available_staging(ID3D11DeviceContext& context, std::array<Staging, 2>& slots) {
    for (auto& slot : slots) {
        if (slot.retired) {
            D3D11_MAPPED_SUBRESOURCE discarded{};
            const auto status = context.Map(
                slot.texture.Get(), 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, &discarded);
            if (status == DXGI_ERROR_WAS_STILL_DRAWING) {
                continue;
            }
            check(status, "reclaim busy desktop staging texture");
            context.Unmap(slot.texture.Get(), 0);
            slot.retired = false;
        }
        return &slot;
    }
    return nullptr;
}

static void missed_frame(const Output& output, const DXGI_OUTDUPL_FRAME_INFO& info,
                         const char* reason, ULONGLONG waitMs, bool wasBusy, std::mutex& log) {
    const std::lock_guard guard(log);
    std::printf("{\"event\":\"frame-missed\",\"output\":\"%ls\",\"present_qpc\":%lld,"
                "\"accumulated\":%u,\"masked\":%s,\"reason\":\"%s\",\"wait_ms\":%llu,\"hresult\":%s}\n",
                output.name.c_str(), info.LastPresentTime.QuadPart, info.AccumulatedFrames,
                info.ProtectedContentMaskedOut ? "true" : "false", reason, waitMs,
                wasBusy ? "\"0x887A000A\"" : "null");
    std::fflush(stdout);
}

static bool stop_file_ready(const wchar_t* path) {
    if (!path) {
        return false;
    }
    const auto attributes = GetFileAttributesW(path);
    if (attributes == INVALID_FILE_ATTRIBUTES) {
        if (GetLastError() == ERROR_FILE_NOT_FOUND) {
            return false;
        }
        throw std::runtime_error("read the recorder stop receipt");
    }
    if (attributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT)) {
        throw std::runtime_error("invalid recorder stop receipt");
    }
    return true;
}

static void record(Output& output, ULONGLONG start, unsigned long duration,
                   std::mutex& log, std::atomic_bool& failed, bool boundedReadback,
                   const wchar_t* stopPath, std::atomic_bool& stopObserved) {
    try {
        std::array<Staging, 2> slots;
        D3D11_TEXTURE2D_DESC desc{};
        while (!failed && elapsed(start) < duration) {
            if (stop_file_ready(stopPath)) {
                stopObserved = true;
                break;
            }
            DXGI_OUTDUPL_FRAME_INFO info{};
            ComPtr<IDXGIResource> resource;
            const auto result = output.duplication->AcquireNextFrame(10, &info, &resource);
            if (result == DXGI_ERROR_WAIT_TIMEOUT) {
                continue;
            }
            check(result, "AcquireNextFrame");
            Frame frame{*output.duplication.Get()};
            if (!info.LastPresentTime.QuadPart) {
                continue;
            }

            ComPtr<ID3D11Texture2D> texture;
            check(resource.As(&texture), "query desktop texture");
            D3D11_TEXTURE2D_DESC present{};
            if (boundedReadback) {
                texture->GetDesc(&present);
                if (desc.Width && (present.Width != desc.Width || present.Height != desc.Height ||
                    present.Format != desc.Format || present.MipLevels != desc.MipLevels ||
                    present.ArraySize != desc.ArraySize || present.SampleDesc.Count != desc.SampleDesc.Count ||
                    present.SampleDesc.Quality != desc.SampleDesc.Quality)) {
                    throw std::runtime_error("desktop texture layout changed during readback");
                }
            }
            auto* slot = boundedReadback ? available_staging(*output.context.Get(), slots) : &slots[0];
            if (!slot) {
                missed_frame(output, info, "staging-busy", 0, true, log);
                continue;
            }
            if (!slot->texture) {
                if (boundedReadback) {
                    desc = present;
                } else {
                    texture->GetDesc(&desc);
                }
                if (desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM) {
                    throw std::runtime_error("unexpected desktop format");
                }
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.MiscFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
                check(output.device->CreateTexture2D(&desc, nullptr, &slot->texture), "create staging texture");
            }
            if (boundedReadback && elapsed(start) >= duration) {
                missed_frame(output, info, "recording-deadline", 0, false, log);
                break;
            }
            output.context->CopyResource(slot->texture.Get(), texture.Get());
            D3D11_MAPPED_SUBRESOURCE data{};
            if (boundedReadback) {
                output.context->Flush();
                const auto queued = GetTickCount64();
                bool wasBusy = false;
                bool mappedFrame = false;
                while (elapsed(queued) < 250 && elapsed(start) < duration) {
                    const auto mapped = output.context->Map(
                        slot->texture.Get(), 0, D3D11_MAP_READ, D3D11_MAP_FLAG_DO_NOT_WAIT, &data);
                    if (mapped != DXGI_ERROR_WAS_STILL_DRAWING) {
                        check(mapped, "map desktop texture without waiting");
                        mappedFrame = true;
                        break;
                    }
                    wasBusy = true;
                    Sleep(5);
                }
                if (!mappedFrame) {
                    // Only reclaim this texture once its abandoned GPU copy can be mapped.
                    slot->retired = true;
                    const auto reason = elapsed(start) >= duration ? "recording-deadline" : "map-busy-timeout";
                    missed_frame(output, info, reason, elapsed(queued), wasBusy, log);
                    continue;
                }
            } else {
                check(output.context->Map(slot->texture.Get(), 0, D3D11_MAP_READ, 0, &data), "map desktop texture");
            }
            if (boundedReadback && (!data.pData || data.RowPitch / sizeof(std::uint32_t) < desc.Width)) {
                output.context->Unmap(slot->texture.Get(), 0);
                throw std::runtime_error("invalid mapped desktop texture layout");
            }
            unsigned long long pink = 0;
            unsigned long long green = 0;
            for (UINT y = 0; y < desc.Height; ++y) {
                const auto* row = reinterpret_cast<const std::uint32_t*>(
                    static_cast<const BYTE*>(data.pData) + static_cast<size_t>(y) * data.RowPitch);
                for (UINT x = 0; x < desc.Width; ++x) {
                    const auto rgb = row[x] & 0x00ffffff;
                    pink += rgb == 0xEA34B9;
                    green += rgb == 0x24C78F;
                }
            }
            output.context->Unmap(slot->texture.Get(), 0);

            const std::lock_guard guard(log);
            std::printf("{\"event\":\"frame\",\"output\":\"%ls\",\"present_qpc\":%lld,"
                        "\"width\":%u,\"height\":%u,\"accumulated\":%u,\"masked\":%s,"
                        "\"pink\":%llu,\"green\":%llu}\n",
                        output.name.c_str(), info.LastPresentTime.QuadPart, desc.Width, desc.Height,
                        info.AccumulatedFrames, info.ProtectedContentMaskedOut ? "true" : "false",
                        pink, green);
            std::fflush(stdout);
        }
    } catch (const std::exception& error) {
        failed = true;
        std::fprintf(stderr, "pixel recorder (%ls): %s\n", output.name.c_str(), error.what());
    }
}

int wmain(int argc, wchar_t** argv) {
    try {
        if (argc < 2) {
            throw std::runtime_error("usage: pixels --list | SECONDS [--bounded-readback [--stop-file PATH]] DISPLAY [DISPLAY ...]");
        }
        const bool list = argc == 2 && std::wstring(argv[1]) == L"--list";
        const bool boundedReadback = !list && argc >= 3 && std::wstring(argv[2]) == L"--bounded-readback";
        const bool stopRequested = boundedReadback && argc >= 4 && std::wstring(argv[3]) == L"--stop-file";
        const int firstDisplay = stopRequested ? 5 : boundedReadback ? 3 : 2;
        if (!list && argc <= firstDisplay) {
            throw std::runtime_error("specify each user output by DISPLAY name");
        }
        const auto* stopPath = stopRequested ? argv[4] : nullptr;
        if (stop_file_ready(stopPath)) {
            throw std::runtime_error("expected a fresh recorder stop receipt");
        }
        const auto duration = list ? 0 : number(argv[1], 1, 600) * 1000;
        std::vector<Output> outputs;
        ComPtr<IDXGIFactory1> factory;
        check(CreateDXGIFactory1(IID_PPV_ARGS(&factory)), "create DXGI factory");
        for (UINT a = 0; ; ++a) {
            ComPtr<IDXGIAdapter1> adapter;
            const auto adapterStatus = factory->EnumAdapters1(a, &adapter);
            if (adapterStatus == DXGI_ERROR_NOT_FOUND) {
                break;
            }
            check(adapterStatus, "enumerate adapters");
            for (UINT n = 0; ; ++n) {
                ComPtr<IDXGIOutput> candidate;
                const auto outputStatus = adapter->EnumOutputs(n, &candidate);
                if (outputStatus == DXGI_ERROR_NOT_FOUND) {
                    break;
                }
                check(outputStatus, "enumerate outputs");
                DXGI_OUTPUT_DESC desc{};
                check(candidate->GetDesc(&desc), "describe output");
                if (!desc.AttachedToDesktop) {
                    continue;
                }
                std::wstring name(desc.DeviceName);
                // Use the DISPLAYn suffix rather than embedding the Win32 path in JSON.
                name = name.substr(name.find_last_of(L'\\') + 1);
                if (list) {
                    std::printf("%ls %ld,%ld,%ld,%ld\n", name.c_str(), desc.DesktopCoordinates.left,
                                desc.DesktopCoordinates.top, desc.DesktopCoordinates.right,
                                desc.DesktopCoordinates.bottom);
                    continue;
                }
                for (int i = firstDisplay; i < argc; ++i) {
                    if (name != argv[i]) {
                        continue;
                    }
                    Output output;
                    output.name = name;
                    check(D3D11CreateDevice(adapter.Get(), D3D_DRIVER_TYPE_UNKNOWN, nullptr, 0,
                                            nullptr, 0, D3D11_SDK_VERSION, &output.device,
                                            nullptr, &output.context), "create D3D11 device");
                    ComPtr<IDXGIOutput1> compatible;
                    check(candidate.As(&compatible), "query DXGI output");
                    check(compatible->DuplicateOutput(output.device.Get(), &output.duplication),
                          "duplicate output");
                    outputs.push_back(std::move(output));
                    break;
                }
            }
        }
        if (list) {
            return 0;
        }
        if (outputs.size() != static_cast<size_t>(argc - firstDisplay)) {
            throw std::runtime_error("each requested display must be attached and listed once");
        }
        std::mutex log;
        std::atomic_bool failed{false};
        std::atomic_bool stopObserved{false};
        const auto start = GetTickCount64();
        std::vector<std::jthread> workers;
        std::printf("{\"event\":\"ready\",\"outputs\":%zu%s}\n", outputs.size(),
                    boundedReadback ? ",\"bounded_readback\":true,\"recoverable_frame_misses\":true" : "");
        std::fflush(stdout);
        for (auto& output : outputs) {
            workers.emplace_back(record, std::ref(output), start, duration,
                                 std::ref(log), std::ref(failed), boundedReadback, stopPath, std::ref(stopObserved));
        }
        workers.clear();
        if (!factory->IsCurrent()) {
            throw std::runtime_error("DXGI adapter topology changed during capture");
        }
        if (!failed) {
            if (boundedReadback) {
                std::printf("{\"event\":\"done\",\"end_reason\":\"%s\"}\n", stopObserved ? "requested" : "deadline");
            } else {
                std::puts("{\"event\":\"done\"}");
            }
        }
        return failed ? 1 : 0;
    } catch (const std::exception& error) {
        std::fprintf(stderr, "pixel recorder: %s\n", error.what());
        return 1;
    }
}
