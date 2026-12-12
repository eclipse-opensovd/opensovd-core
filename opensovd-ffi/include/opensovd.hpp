/*
 * SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
 * SPDX-License-Identifier: Apache-2.0
 */

/* Header-only C++17 binding over opensovd.h. */

#ifndef OPENSOVD_HPP
#define OPENSOVD_HPP

#include "opensovd.h"

#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <string_view>
#include <utility>

static_assert(OPENSOVD_ABI_VERSION == 1, "opensovd.hpp is written against ABI version 1");

namespace opensovd {

enum class ReadStatus : opensovd_read_status {
    kOk = OPENSOVD_READ_OK,
    kError = OPENSOVD_READ_ERROR,
    kCancelled = OPENSOVD_READ_CANCELLED,
    kFailed = OPENSOVD_READ_FAILED,
    kBusy = OPENSOVD_READ_BUSY,
    kNotFound = OPENSOVD_READ_NOT_FOUND,
};

// Owns one started read. It is completed exactly once: explicitly, or as
// failed when it is destroyed or overwritten uncompleted.
class ReadRequest {
public:
    explicit ReadRequest(opensovd_read_request* request) noexcept : request_(request) {}
    ReadRequest(ReadRequest&& other) noexcept : request_(std::exchange(other.request_, nullptr)) {}
    ReadRequest& operator=(ReadRequest&& other) noexcept {
        if (this != &other) {
            Fail(ReadStatus::kFailed);
            request_ = std::exchange(other.request_, nullptr);
        }
        return *this;
    }
    ReadRequest(const ReadRequest&) = delete;
    ReadRequest& operator=(const ReadRequest&) = delete;
    ~ReadRequest() { Fail(ReadStatus::kFailed); }

    // Matches the id DataReader::Cancel receives; NULL once completed.
    const void* Id() const noexcept { return request_; }

    // json is the data value; Core copies it before this returns.
    void Complete(std::string_view json) noexcept {
        Finish(ReadStatus::kOk, 0, reinterpret_cast<const std::uint8_t*>(json.data()), json.size());
    }

    // code is only used with kError, e.g. for a UDS negative response code.
    void Fail(ReadStatus status, std::uint32_t code = 0) noexcept { Finish(status, code, nullptr, 0); }

private:
    void Finish(ReadStatus status, std::uint32_t code, const std::uint8_t* data, std::size_t size) noexcept {
        if (request_ != nullptr) {
            opensovd_read_complete(std::exchange(request_, nullptr),
                                   static_cast<opensovd_read_status>(status), code, data, size);
        }
    }

    opensovd_read_request* request_;
};

class DataReader {
public:
    virtual ~DataReader() = default;

    // Called on a Core thread and must return promptly. The request may be
    // completed later, on any thread. An exception fails the read.
    virtual void Read(ReadRequest request) = 0;

    // Core no longer needs the read with this id. It must still be completed,
    // typically with kCancelled. May arrive after it was completed.
    virtual void Cancel(const void* id) noexcept { static_cast<void>(id); }
};

struct ReaderOptions {
    std::string entity;
    std::string id;
    std::string name;
    std::string category = "currentData";
    // JSON schema of the value; empty for none.
    std::string schema;
    std::uint32_t max_pending = 8;
    // 0 waits forever.
    std::uint32_t timeout_ms = 0;
};

namespace detail {

inline opensovd_str Str(const std::string& text) noexcept { return opensovd_str{text.data(), text.size()}; }

inline DataReader& Reader(void* context) noexcept { return **static_cast<std::shared_ptr<DataReader>*>(context); }

// C linkage for the callbacks; the prefix keeps the symbols unique.
extern "C" inline void opensovd_hpp_start(void* context, opensovd_read_request* request) noexcept {
    ReadRequest owned(request);
    try {
        Reader(context).Read(std::move(owned));
    } catch (...) {
        // The request was destroyed during unwinding, which failed it.
    }
}

extern "C" inline void opensovd_hpp_cancel(void* context, opensovd_read_request* request) noexcept {
    Reader(context).Cancel(request);
}

extern "C" inline void opensovd_hpp_release(void* context) noexcept {
    delete static_cast<std::shared_ptr<DataReader>*>(context);
}

}  // namespace detail

// Registers reader for options.entity and options.id. On success Core shares
// ownership of reader until it releases it; registry is not kept.
inline opensovd_status Register(opensovd_registry* registry, const ReaderOptions& options,
                                std::shared_ptr<DataReader> reader) {
    if (!reader) {
        return OPENSOVD_INVALID_ARGUMENT;
    }
    auto context = std::make_unique<std::shared_ptr<DataReader>>(std::move(reader));
    opensovd_data_reader c_reader{};
    c_reader.struct_size = sizeof(c_reader);
    c_reader.entity = detail::Str(options.entity);
    c_reader.id = detail::Str(options.id);
    c_reader.name = detail::Str(options.name);
    c_reader.category = detail::Str(options.category);
    c_reader.schema = detail::Str(options.schema);
    c_reader.max_pending = options.max_pending;
    c_reader.timeout_ms = options.timeout_ms;
    c_reader.context = context.get();
    c_reader.start = &detail::opensovd_hpp_start;
    c_reader.cancel = &detail::opensovd_hpp_cancel;
    c_reader.release = &detail::opensovd_hpp_release;
    const opensovd_status status = opensovd_data_register(registry, &c_reader);
    if (status == OPENSOVD_OK) {
        static_cast<void>(context.release());
    }
    return status;
}

}  // namespace opensovd

#endif /* OPENSOVD_HPP */
