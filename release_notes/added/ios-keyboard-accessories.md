gpui_platform_ios: Show the focused input's `TextInputConfiguration::accessory_keys`
above the software keyboard. Keys send the same events as hardware keys.
A modifier stays highlighted until the next key on the toolbar or keyboard.
For example, tapping Control and then C sends Ctrl+C to a terminal.
