// Run with python3 test_frame_worker.py. The shim models Win32 waits and WDF reentry.
#include "../Protocol.h"

#include <atomic>
#include <cassert>
#include <chrono>
#include <condition_variable>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <functional>
#include <memory>
#include <mutex>
#include <thread>
using namespace std::chrono_literals;
using DWORD = unsigned long;
using ULONG = unsigned long;
using LPCWSTR = const wchar_t*;
using IDDCX_ADAPTER = void*;
using IDDCX_SWAPCHAIN = void*;
using LUID = int;
using HMODULE = void*;
using HRESULT = long;
struct Event {
    std::mutex mutex;
    std::condition_variable changed;
    bool signaled = false;
};
struct Handle {
    std::shared_ptr<Event> event = std::make_shared<Event>();
};
using HANDLE = Handle*;
constexpr DWORD WAIT_OBJECT_0 = 0, WAIT_TIMEOUT = 258;
constexpr int GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS = 1, SYNCHRONIZE = 1, FAST_FAIL_FATAL_APP_EXIT = 7;
constexpr int TRUE = 1, FALSE = 0;
#define WINAPI
HANDLE CreateEventW(void*, int, int, void*) { return new Handle; }
HANDLE GetCurrentProcess() { return nullptr; }
bool DuplicateHandle(HANDLE, HANDLE, HANDLE, HANDLE* out, int, int, int) {
    *out = new Handle;
    return true;
}
bool GetModuleHandleExW(int, LPCWSTR, HMODULE* out) {
    *out = reinterpret_cast<void*>(1);
    return true;
}
void FreeLibrary(HMODULE) {}
void CloseHandle(HANDLE handle) { delete handle; }
bool SetEvent(HANDLE handle) {
    auto& event = *handle->event;
    std::lock_guard lock(event.mutex);
    event.signaled = true;
    event.changed.notify_all();
    return true;
}
DWORD WaitForSingleObject(HANDLE handle, DWORD timeout) {
    auto& event = *handle->event;
    std::unique_lock lock(event.mutex);
    return event.changed.wait_for(lock, std::chrono::milliseconds(timeout),
        [&] { return event.signaled; }) ? WAIT_OBJECT_0 : WAIT_TIMEOUT;
}
std::atomic<DWORD> nextId{0};
thread_local DWORD currentId = ++nextId;
DWORD GetCurrentThreadId() { return currentId; }
struct ExitThread {};
[[noreturn]] void FreeLibraryAndExitThread(HMODULE, DWORD) { throw ExitThread{}; }
HANDLE CreateThread(void*, int, DWORD(*entry)(void*), void* arg, int, DWORD* out) {
    auto handle = new Handle;
    *out = ++nextId;
    const DWORD id = *out;
    std::thread([id, entry, arg, event = handle->event] {
        currentId = id;
        try { entry(arg); }
        catch (const ExitThread&) {}
        Handle completion{event};
        SetEvent(&completion);
    }).detach();
    return handle;
}
struct IDARG_IN_SETSWAPCHAIN { IDDCX_SWAPCHAIN hSwapChain; LUID RenderAdapterLuid; };
struct IDARG_IN_REPORTCRITICALERROR { ULONG MajorErrorCode, MinorErrorCode; };
struct Critical { ULONG code; };
void IddCxReportCriticalError(IDDCX_ADAPTER, const IDARG_IN_REPORTCRITICALERROR* error) {
    assert(error->MajorErrorCode == 0xb5);
    throw Critical{error->MinorErrorCode};
}
[[noreturn]] void __fastfail(int) { std::abort(); }
HANDLE AvSetMmThreadCharacteristicsW(LPCWSTR, DWORD*) { return nullptr; }
void AvRevertMmThreadCharacteristics(HANDLE) {}
bool FAILED(HRESULT result) { return result < 0; }
std::function<HRESULT(IDDCX_SWAPCHAIN)> reportFrame;
HRESULT IddCxSwapChainFinishedProcessingFrame(IDDCX_SWAPCHAIN swapChain) {
    return reportFrame(swapChain);
}
using FinishFrame = std::function<bool()>;
std::function<void(const FinishFrame&)> render;
std::function<void()> deleteSwapChain;
void WdfObjectDelete(IDDCX_SWAPCHAIN) { deleteSwapChain(); }
#include "FrameWorkerForTest.h"

int main() {
    const IDARG_IN_SETSWAPCHAIN assignment{};
    std::atomic<int> deletes = 0;
    auto renderEntered = new Handle;
    auto renderContinue = new Handle;

    // The active generation reports successful acknowledgments only.
    // A replacement starts at zero and the stopped worker reports no state.
    {
        auto worker = new FrameWorker(nullptr, assignment, 31);
        const FrameWorker replacement(nullptr, assignment, 72);
        unsigned attempts = 0;
        reportFrame = [&](IDDCX_SWAPCHAIN) { return ++attempts == 1 ? 0 : -1; };
        render = [&](const FinishFrame& finish) {
            assert(worker->Snapshot().generation == 31);
            assert(worker->Snapshot().completedFrames == 0);
            assert(finish());
            assert(worker->Snapshot().completedFrames == 1);
            assert(!finish());
            assert(worker->Snapshot().completedFrames == 1);
            assert(replacement.Snapshot().generation == 72);
            assert(replacement.Snapshot().completedFrames == 0);
            SetEvent(renderEntered);
            assert(WaitForSingleObject(renderContinue, 2000) == WAIT_OBJECT_0);
        };
        deleteSwapChain = [&] {
            worker->Stop(false);
            assert(worker->Snapshot().generation == 0);
            assert(worker->Snapshot().completedFrames == 0);
        };
        assert(worker->Start(nullptr));
        worker->Publish();
        assert(WaitForSingleObject(renderEntered, 2000) == WAIT_OBJECT_0);
        SetEvent(renderContinue);
        worker->Stop(true);
        worker->Stop(false);
        assert(worker->Snapshot().generation == 0);
        worker->Release();

        CloseHandle(renderEntered);
        CloseHandle(renderContinue);
        renderEntered = new Handle;
        renderContinue = new Handle;
    }

    // A cancellation racing an active render gives deletion to the unassign
    // callback. Its synchronous cleanup can reenter Stop on the same thread.
    {
        auto worker = new FrameWorker(nullptr, assignment, 1);
        render = [&](const FinishFrame&) {
            SetEvent(renderEntered);
            assert(WaitForSingleObject(renderContinue, 2000) == WAIT_OBJECT_0);
        };
        deleteSwapChain = [&] {
            ++deletes;
            worker->Stop(false);
        };
        assert(worker->Start(nullptr));
        worker->Publish();
        assert(WaitForSingleObject(renderEntered, 2000) == WAIT_OBJECT_0);
        std::thread unblock([&] {
            std::this_thread::sleep_for(30ms);
            SetEvent(renderContinue);
        });
        worker->Stop(true);
        unblock.join();
        assert(deletes == 1);
        worker->Release();
    }

    // Natural failure permits reentrant unassign on another thread and
    // cleanup on the worker that is performing WdfObjectDelete.
    {
        auto worker = new FrameWorker(nullptr, assignment, 1);
        auto deleteComplete = new Handle;
        render = [](const FinishFrame&) {};
        deleteSwapChain = [&] {
            ++deletes;
            std::thread unassign([&] { worker->Stop(true); });
            unassign.join();
            worker->Stop(false);
            SetEvent(deleteComplete);
        };
        assert(worker->Start(nullptr));
        worker->Publish();
        assert(WaitForSingleObject(deleteComplete, 2000) == WAIT_OBJECT_0);
        worker->Stop(false);
        CloseHandle(deleteComplete);
        assert(deletes == 2);
        worker->Release();
    }

    // A renderer that stalls past the deadline reports a critical error and
    // performs no deletion or disposal while the rendering code is in flight.
    {
        auto worker = new FrameWorker(nullptr, assignment, 1);
        CloseHandle(renderEntered);
        CloseHandle(renderContinue);
        renderEntered = new Handle;
        renderContinue = new Handle;
        render = [&](const FinishFrame&) {
            SetEvent(renderEntered);
            assert(WaitForSingleObject(renderContinue, 5000) == WAIT_OBJECT_0);
        };
        deleteSwapChain = [&] { ++deletes; };
        assert(worker->Start(nullptr));
        worker->Publish();
        assert(WaitForSingleObject(renderEntered, 2000) == WAIT_OBJECT_0);
        const auto started = std::chrono::steady_clock::now();
        try {
            worker->Stop(true);
            assert(false);
        } catch (const Critical& error) {
            assert(error.code == 3);
        }
        const auto elapsed = std::chrono::steady_clock::now() - started;
        assert(elapsed >= 1900ms && elapsed < 4500ms);
        assert(deletes == 2);
        SetEvent(renderContinue);
        worker->Stop(false);
        worker->Release();
        assert(deletes == 2);
    }

    // A frame DDI that reenters unassign on the render thread cannot wait
    // for itself. The production path reports a critical error immediately.
    {
        auto worker = new FrameWorker(nullptr, assignment, 1);
        auto reported = new Handle;
        render = [&](const FinishFrame&) {
            try {
                worker->Stop(true);
                assert(false);
            } catch (const Critical& error) {
                assert(error.code == 7);
            }
            SetEvent(reported);
        };
        deleteSwapChain = [&] { ++deletes; };
        assert(worker->Start(nullptr));
        worker->Publish();
        assert(WaitForSingleObject(reported, 1000) == WAIT_OBJECT_0);
        worker->Stop(false);
        CloseHandle(reported);
        worker->Release();
        assert(deletes == 2);
    }

    CloseHandle(renderEntered);
    CloseHandle(renderContinue);
    puts("Passed cancellation, deletion reentry, deadline, and render-thread self-reentry");
}
