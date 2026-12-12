/*
 * SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
 * SPDX-License-Identifier: Apache-2.0
 */

/* C component for tests/http.rs. It also pins the v1 ABI independently of the
 * generated header: a failing assertion here is an ABI break, not a test to update. */

#include "opensovd.h"

#include <string.h>

struct abi_v1_str {
    const char *data;
    size_t len;
};

struct abi_v1_data_reader {
    size_t struct_size;
    struct abi_v1_str entity, id, name, category, schema;
    uint32_t max_pending, timeout_ms;
    void *context;
    void (*start)(void *, opensovd_read_request *);
    void (*cancel)(void *, opensovd_read_request *);
    void (*release)(void *);
};

#define ABI_V1_FIELD(field) \
    _Static_assert(offsetof(opensovd_data_reader, field) == offsetof(struct abi_v1_data_reader, field), #field)

_Static_assert(sizeof(opensovd_str) == sizeof(struct abi_v1_str), "opensovd_str size");
_Static_assert(sizeof(opensovd_data_reader) == sizeof(struct abi_v1_data_reader), "opensovd_data_reader size");
ABI_V1_FIELD(entity);
ABI_V1_FIELD(schema);
ABI_V1_FIELD(max_pending);
ABI_V1_FIELD(timeout_ms);
ABI_V1_FIELD(context);
ABI_V1_FIELD(start);
ABI_V1_FIELD(release);
_Static_assert(sizeof(opensovd_status) == 1 && sizeof(opensovd_read_status) == 1, "status size");
_Static_assert(OPENSOVD_ABI_VERSION == 1, "ABI version");
_Static_assert(OPENSOVD_OK == 0 && OPENSOVD_INVALID_ARGUMENT == 1 && OPENSOVD_ALREADY_REGISTERED == 2, "status");
_Static_assert(OPENSOVD_READ_OK == 0 && OPENSOVD_READ_ERROR == 1 && OPENSOVD_READ_CANCELLED == 2 &&
                   OPENSOVD_READ_FAILED == 3 && OPENSOVD_READ_BUSY == 4 && OPENSOVD_READ_NOT_FOUND == 5,
               "read status");

static int released;

static opensovd_str text(const char *value) {
    opensovd_str result = {value, strlen(value)};
    return result;
}

static void read_version(void *context, opensovd_read_request *request) {
    /* Not NUL-terminated on purpose: Core must copy exactly len bytes. */
    static const char json[] = {'{', '"', 'v', 'a', 'l', 'u', 'e', '"', ':', '"', '1', '"', '}'};
    (void)context;
    opensovd_read_complete(request, OPENSOVD_READ_OK, 0, (const uint8_t *)json, sizeof(json));
}

static void read_out_of_range(void *context, opensovd_read_request *request) {
    (void)context;
    opensovd_read_complete(request, OPENSOVD_READ_ERROR, 0x31, NULL, 0);
}

static void read_not_found(void *context, opensovd_read_request *request) {
    (void)context;
    opensovd_read_complete(request, OPENSOVD_READ_NOT_FOUND, 0, NULL, 0);
}

static void release(void *context) { ++*(int *)context; }

int c_consumer_released(void) { return released; }

/* Returns 0, or the number of the first failed check. */
int c_consumer_register(opensovd_registry *registry) {
    opensovd_data_reader reader;
    memset(&reader, 0, sizeof(reader));
    reader.struct_size = sizeof(reader);
    reader.entity = text("c-app");
    reader.id = text("version");
    reader.name = text("Version");
    reader.category = text("identData");
    reader.max_pending = 1;
    reader.context = &released;
    reader.release = release;
    if (opensovd_abi_version() != OPENSOVD_ABI_VERSION) return 1;
    if (opensovd_data_register(registry, &reader) != OPENSOVD_INVALID_ARGUMENT) return 2;
    reader.start = read_version;
    if (opensovd_data_register(NULL, &reader) != OPENSOVD_INVALID_ARGUMENT) return 3;
    if (opensovd_data_register(registry, NULL) != OPENSOVD_INVALID_ARGUMENT) return 4;
    reader.schema = text("{not json");
    if (opensovd_data_register(registry, &reader) != OPENSOVD_INVALID_ARGUMENT) return 5;
    reader.schema = text("{\"type\":\"object\"}");
    reader.struct_size = sizeof(reader) - 1;
    if (opensovd_data_register(registry, &reader) != OPENSOVD_INVALID_ARGUMENT) return 6;
    reader.struct_size = sizeof(reader);
    if (opensovd_data_register(registry, &reader) != OPENSOVD_OK) return 7;
    if (opensovd_data_register(registry, &reader) != OPENSOVD_ALREADY_REGISTERED) return 8;
    reader.id = text("out-of-range");
    reader.start = read_out_of_range;
    reader.schema = text("");
    if (opensovd_data_register(registry, &reader) != OPENSOVD_OK) return 9;
    reader.id = text("not-found");
    reader.start = read_not_found;
    if (opensovd_data_register(registry, &reader) != OPENSOVD_OK) return 11;
    if (opensovd_read_complete(NULL, OPENSOVD_READ_OK, 0, NULL, 0) != OPENSOVD_INVALID_ARGUMENT) return 10;
    return 0;
}
