// Run with python3 test_control_drain.py.
#include <atomic>
#include <cassert>
#include <condition_variable>
#include <cstdint>
#include <cstdlib>
#include <mutex>
#include <string_view>
#include <thread>

#define CALLBACK
using DWORD = std::uint32_t;
using LONGLONG = std::int64_t;
using ULONGLONG = std::uint64_t;
using NTSTATUS = int;
using SRWLOCK = std::mutex;
using CONDITION_VARIABLE = std::condition_variable;
using PTP_CALLBACK_INSTANCE = void*;
constexpr int TRUE = 1, FALSE = 0, FAST_FAIL_FATAL_APP_EXIT = 7;
constexpr DWORD INFINITE = UINT32_MAX;
constexpr NTSTATUS STATUS_SUCCESS = 0;
struct FILETIME { DWORD low, high; };

struct ControlState {
    SRWLOCK lock;
    CONDITION_VARIABLE inlineDrained;
    struct {
        bool running = true;
        unsigned inlineCount = 0;
        void Close() { running = false; }
    } admission;
    int departures[1]{};
    int timer = 0;
};
using WDFDEVICE = ControlState*;
ControlState* GetControlState(WDFDEVICE device) { return device; }
void AcquireSRWLockExclusive(SRWLOCK* lock) { lock->lock(); }
void ReleaseSRWLockExclusive(SRWLOCK* lock) { lock->unlock(); }

std::atomic<bool> operationLive{false};
std::atomic<bool> drainWaiting{false};
std::atomic<bool> reportEntered{false};
std::atomic<bool> stopReturned{false};
bool stallDeparture = false;
std::mutex heldDeparture;
std::mutex heldReport;

bool SleepConditionVariableSRW(CONDITION_VARIABLE* signal, SRWLOCK* lock, DWORD, int)
{
    std::unique_lock guard(*lock, std::adopt_lock);
    drainWaiting = true;
    signal->wait(guard);
    guard.release();
    return true;
}

void WdfTimerStop(int, bool) {}
void WdfWorkItemFlush(int)
{
    if (stallDeparture) {
        drainWaiting = true;
        std::lock_guard wait(heldDeparture);
    }
}

struct Timer;
using PTP_TIMER = Timer*;
using TimerCallback = void(*)(PTP_CALLBACK_INSTANCE, void*, PTP_TIMER);
struct Timer {
    TimerCallback callback = nullptr;
    void* context = nullptr;
    std::atomic<bool> armed{false};
};
Timer timer;

PTP_TIMER CreateThreadpoolTimer(TimerCallback callback, void* context, void*)
{
    timer.callback = callback;
    timer.context = context;
    return &timer;
}
void SetThreadpoolTimer(PTP_TIMER value, const FILETIME* due, DWORD period, DWORD)
{
    if (due) {
        const auto interval = (static_cast<ULONGLONG>(due->high) << 32) | due->low;
        assert(interval == static_cast<ULONGLONG>(-10000LL * 10000));
        assert(period == 2000);
    }
    value->armed = due != nullptr;
}
void WaitForThreadpoolTimerCallbacks(PTP_TIMER value, bool cancel)
{
    assert(!value->armed && cancel);
}
void CloseThreadpoolTimer(PTP_TIMER value) { assert(!value->armed); }
void CallbackMayRunLong(PTP_CALLBACK_INSTANCE) {}

[[noreturn]] void BsdFailControlDrain(WDFDEVICE device, unsigned reason)
{
    assert(reason == 8);
    assert(!device->admission.running);
    assert(operationLive && !stopReturned);
    if (!stallDeparture) {
        std::_Exit(8);
    }
    reportEntered = true;
    std::lock_guard wait(heldReport);
    std::abort();
}

[[noreturn]] void __fastfail(int code)
{
    assert(code == FAST_FAIL_FATAL_APP_EXIT);
    assert(reportEntered && operationLive && !stopReturned);
    std::_Exit(9);
}

#include "ControlDrainForTest.h"

int main(int argc, char** argv)
{
    assert(argc == 2);
    ControlState control;
    const std::string_view scenario(argv[1]);
    if (scenario == "complete") {
        assert(BsdControlStop(&control) == STATUS_SUCCESS);
        assert(!control.admission.running && !timer.armed);
        return 0;
    }

    stallDeparture = scenario == "departure";
    control.admission.inlineCount = stallDeparture ? 0 : 1;
    heldDeparture.lock();
    heldReport.lock();
    operationLive = true;
    std::thread stopping([&] {
        BsdControlStop(&control);
        stopReturned = true;
    });
    while (!drainWaiting) {
        std::this_thread::yield();
    }
    assert(timer.armed && !stopReturned);
    std::thread reporting([&] { timer.callback(nullptr, timer.context, &timer); });
    if (!stallDeparture) {
        reporting.join();
        std::abort();
    }

    // Model the next periodic tick executing while reporting still waits.
    while (!reportEntered) {
        std::this_thread::yield();
    }
    timer.callback(nullptr, timer.context, &timer);
    std::abort();
}
