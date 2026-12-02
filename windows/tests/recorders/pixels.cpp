#include "common.h"

#include <d3d11.h>
#include <dxgi1_2.h>
#include <wrl/client.h>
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

static void record(Output& output, ULONGLONG start, unsigned long duration,
                   std::mutex& log, std::atomic_bool& failed) {
    try {
        ComPtr<ID3D11Texture2D> staging;
        D3D11_TEXTURE2D_DESC desc{};
        while (!failed && elapsed(start) < duration) {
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
            if (!staging) {
                texture->GetDesc(&desc);
                if (desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM) {
                    throw std::runtime_error("unexpected desktop format");
                }
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.MiscFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
                check(output.device->CreateTexture2D(&desc, nullptr, &staging), "create staging texture");
            }
            output.context->CopyResource(staging.Get(), texture.Get());
            D3D11_MAPPED_SUBRESOURCE data{};
            check(output.context->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &data), "map desktop texture");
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
            output.context->Unmap(staging.Get(), 0);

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
            throw std::runtime_error("usage: pixels --list | SECONDS DISPLAY [DISPLAY ...]");
        }
        const bool list = argc == 2 && std::wstring(argv[1]) == L"--list";
        if (!list && argc < 3) {
            throw std::runtime_error("specify each user output by DISPLAY name");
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
                for (int i = 2; i < argc; ++i) {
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
        if (outputs.size() != static_cast<size_t>(argc - 2)) {
            throw std::runtime_error("each requested display must be attached and listed once");
        }
        std::mutex log;
        std::atomic_bool failed{false};
        const auto start = GetTickCount64();
        std::vector<std::jthread> workers;
        std::printf("{\"event\":\"ready\",\"outputs\":%zu}\n", outputs.size());
        std::fflush(stdout);
        for (auto& output : outputs) {
            workers.emplace_back(record, std::ref(output), start, duration,
                                 std::ref(log), std::ref(failed));
        }
        workers.clear();
        if (!factory->IsCurrent()) {
            throw std::runtime_error("DXGI adapter topology changed during capture");
        }
        if (!failed) {
            std::puts("{\"event\":\"done\"}");
        }
        return failed ? 1 : 0;
    } catch (const std::exception& error) {
        std::fprintf(stderr, "pixel recorder: %s\n", error.what());
        return 1;
    }
}
