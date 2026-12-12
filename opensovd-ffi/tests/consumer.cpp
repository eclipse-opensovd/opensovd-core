/*
 * SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
 * SPDX-License-Identifier: Apache-2.0
 */

// C++ component for tests/http.rs, written against opensovd.hpp only.

#include "opensovd.hpp"

#include <cstddef>
#include <mutex>
#include <stdexcept>
#include <thread>
#include <utility>
#include <vector>

namespace {

// Completes on its own thread, as a component with its own executor would.
class Version final : public opensovd::DataReader {
public:
    void Read(opensovd::ReadRequest request) override {
        std::thread([request = std::move(request)]() mutable { request.Complete(R"({"value":"2"})"); }).detach();
    }
};

class Throwing final : public opensovd::DataReader {
public:
    void Read(opensovd::ReadRequest) override { throw std::runtime_error("handler failed"); }
};

class NotFound final : public opensovd::DataReader {
public:
    void Read(opensovd::ReadRequest request) override { request.Fail(opensovd::ReadStatus::kNotFound); }
};

// Keeps reads pending until the test finishes or Core cancels them.
class Held final : public opensovd::DataReader {
public:
    void Read(opensovd::ReadRequest request) override {
        const std::lock_guard<std::mutex> lock(mutex_);
        pending_.push_back(std::move(request));
        ++started_;
    }

    void Cancel(const void* id) noexcept override {
        const std::lock_guard<std::mutex> lock(mutex_);
        for (auto& request : pending_) {
            if (request.Id() == id) {
                request.Fail(opensovd::ReadStatus::kCancelled);
                ++cancelled_;
            }
        }
    }

    void Finish() {
        std::vector<opensovd::ReadRequest> pending;
        {
            const std::lock_guard<std::mutex> lock(mutex_);
            pending.swap(pending_);
        }
        for (auto& request : pending) {
            request.Complete(R"({"value":"held"})");
        }
    }

    std::size_t Started() {
        const std::lock_guard<std::mutex> lock(mutex_);
        return started_;
    }

    std::size_t Cancelled() {
        const std::lock_guard<std::mutex> lock(mutex_);
        return cancelled_;
    }

private:
    std::mutex mutex_;
    std::vector<opensovd::ReadRequest> pending_;
    std::size_t started_ = 0;
    std::size_t cancelled_ = 0;
};

const auto held = std::make_shared<Held>();
const auto slow = std::make_shared<Held>();

opensovd::ReaderOptions Options(const char* id) {
    opensovd::ReaderOptions options;
    options.entity = "cpp-app";
    options.id = id;
    options.name = id;
    return options;
}

}  // namespace

extern "C" int cpp_consumer_register(opensovd_registry* registry) {
    if (opensovd::Register(registry, Options("version"), std::make_shared<Version>()) != OPENSOVD_OK) return 1;
    if (opensovd::Register(registry, Options("throwing"), std::make_shared<Throwing>()) != OPENSOVD_OK) return 2;
    if (opensovd::Register(registry, Options("empty"), nullptr) != OPENSOVD_INVALID_ARGUMENT) return 3;
    auto held_options = Options("held");
    held_options.max_pending = 1;
    if (opensovd::Register(registry, held_options, held) != OPENSOVD_OK) return 4;
    auto slow_options = Options("slow");
    slow_options.timeout_ms = 50;
    if (opensovd::Register(registry, slow_options, slow) != OPENSOVD_OK) return 5;
    if (opensovd::Register(registry, Options("not-found"), std::make_shared<NotFound>()) != OPENSOVD_OK) return 6;
    return 0;
}

extern "C" std::size_t cpp_consumer_held_started() { return held->Started(); }

extern "C" void cpp_consumer_held_finish() { held->Finish(); }

extern "C" std::size_t cpp_consumer_slow_cancelled() { return slow->Cancelled(); }
