gpui: `TextInputConfiguration` now has an `accessory_keys: Vec<AccessoryKey>`
field for keys that software keyboards lack. Use `gpui::AccessoryKey` to configure
keys and modifiers. Set the field when constructing a
configuration or end the struct expression with `..Default::default()`.
