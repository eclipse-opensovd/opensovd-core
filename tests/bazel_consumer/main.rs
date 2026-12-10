// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

fn main() {
    let tag = opensovd_models::Tag {
        name: String::from("consumer"),
        description: None,
        translation_id: None,
    };
    assert_eq!(tag.name, "consumer");
}
