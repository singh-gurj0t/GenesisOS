//! The keyboard as Wayland programs are told it is (wl_keyboard.keymap): an
//! XKB keymap, whole (nothing in it refers to files a program may not
//! have), for the US layout. A program's library (libxkbcommon) reads it
//! to turn the keys it's sent (Linux's key codes, plus 8 here) into
//! characters, with Shift, Caps Lock, Ctrl, Alt and the Windows key. Keys
//! held repeat (the program does that, as wl_keyboard's repeat_info says),
//! but the modifier keys don't.

pub const KEYMAP: &str = r#"xkb_keymap {
xkb_keycodes "genesis" {
	minimum = 8;
	maximum = 255;
	<ESC> = 9;
	<AE01> = 10; <AE02> = 11; <AE03> = 12; <AE04> = 13; <AE05> = 14; <AE06> = 15;
	<AE07> = 16; <AE08> = 17; <AE09> = 18; <AE10> = 19; <AE11> = 20; <AE12> = 21;
	<BKSP> = 22; <TAB> = 23;
	<AD01> = 24; <AD02> = 25; <AD03> = 26; <AD04> = 27; <AD05> = 28; <AD06> = 29;
	<AD07> = 30; <AD08> = 31; <AD09> = 32; <AD10> = 33; <AD11> = 34; <AD12> = 35;
	<RTRN> = 36; <LCTL> = 37;
	<AC01> = 38; <AC02> = 39; <AC03> = 40; <AC04> = 41; <AC05> = 42; <AC06> = 43;
	<AC07> = 44; <AC08> = 45; <AC09> = 46; <AC10> = 47; <AC11> = 48;
	<TLDE> = 49; <LFSH> = 50; <BKSL> = 51;
	<AB01> = 52; <AB02> = 53; <AB03> = 54; <AB04> = 55; <AB05> = 56; <AB06> = 57;
	<AB07> = 58; <AB08> = 59; <AB09> = 60; <AB10> = 61;
	<RTSH> = 62; <KPMU> = 63; <LALT> = 64; <SPCE> = 65; <CAPS> = 66;
	<FK01> = 67; <FK02> = 68; <FK03> = 69; <FK04> = 70; <FK05> = 71; <FK06> = 72;
	<FK07> = 73; <FK08> = 74; <FK09> = 75; <FK10> = 76; <FK11> = 95; <FK12> = 96;
	<KPEN> = 104; <RCTL> = 105; <RALT> = 108;
	<HOME> = 110; <UP> = 111; <PGUP> = 112; <LEFT> = 113; <RGHT> = 114;
	<END> = 115; <DOWN> = 116; <PGDN> = 117; <INS> = 118; <DELE> = 119;
	<LWIN> = 133; <RWIN> = 134; <MENU> = 135;
	indicator 1 = "Caps Lock";
};

xkb_types "genesis" {
	type "ONE_LEVEL" {
		modifiers = none;
		level_name[Level1] = "Any";
	};
	type "TWO_LEVEL" {
		modifiers = Shift;
		map[Shift] = Level2;
		level_name[Level1] = "Base";
		level_name[Level2] = "Shift";
	};
	type "ALPHABETIC" {
		modifiers = Shift+Lock;
		map[Shift] = Level2;
		map[Lock] = Level2;
		level_name[Level1] = "Base";
		level_name[Level2] = "Caps";
	};
};

xkb_compat "genesis" {
	interpret.useModMapMods = AnyLevel;
	interpret.repeat = False;
	interpret Shift_L+AnyOfOrNone(all) {
		action = SetMods(modifiers=Shift,clearLocks);
	};
	interpret Shift_R+AnyOfOrNone(all) {
		action = SetMods(modifiers=Shift,clearLocks);
	};
	interpret Control_L+AnyOfOrNone(all) {
		action = SetMods(modifiers=Control,clearLocks);
	};
	interpret Control_R+AnyOfOrNone(all) {
		action = SetMods(modifiers=Control,clearLocks);
	};
	interpret Alt_L+AnyOfOrNone(all) {
		action = SetMods(modifiers=Mod1,clearLocks);
	};
	interpret Alt_R+AnyOfOrNone(all) {
		action = SetMods(modifiers=Mod1,clearLocks);
	};
	interpret Super_L+AnyOfOrNone(all) {
		action = SetMods(modifiers=Mod4,clearLocks);
	};
	interpret Super_R+AnyOfOrNone(all) {
		action = SetMods(modifiers=Mod4,clearLocks);
	};
	interpret Caps_Lock+AnyOfOrNone(all) {
		action = LockMods(modifiers=Lock);
	};
	interpret Any+AnyOf(all) {
		action = SetMods(modifiers=modMapMods,clearLocks);
	};
	indicator "Caps Lock" {
		whichModState = locked;
		modifiers = Lock;
	};
};

xkb_symbols "genesis" {
	name[Group1] = "English (US)";
	key.repeat = True;
	key <ESC> { [ Escape ] };
	key <AE01> { [ 1, exclam ] };
	key <AE02> { [ 2, at ] };
	key <AE03> { [ 3, numbersign ] };
	key <AE04> { [ 4, dollar ] };
	key <AE05> { [ 5, percent ] };
	key <AE06> { [ 6, asciicircum ] };
	key <AE07> { [ 7, ampersand ] };
	key <AE08> { [ 8, asterisk ] };
	key <AE09> { [ 9, parenleft ] };
	key <AE10> { [ 0, parenright ] };
	key <AE11> { [ minus, underscore ] };
	key <AE12> { [ equal, plus ] };
	key <BKSP> { [ BackSpace ] };
	key <TAB> { [ Tab, ISO_Left_Tab ] };
	key <AD01> { [ q, Q ] };
	key <AD02> { [ w, W ] };
	key <AD03> { [ e, E ] };
	key <AD04> { [ r, R ] };
	key <AD05> { [ t, T ] };
	key <AD06> { [ y, Y ] };
	key <AD07> { [ u, U ] };
	key <AD08> { [ i, I ] };
	key <AD09> { [ o, O ] };
	key <AD10> { [ p, P ] };
	key <AD11> { [ bracketleft, braceleft ] };
	key <AD12> { [ bracketright, braceright ] };
	key <RTRN> { [ Return ] };
	key <LCTL> { repeat = No, [ Control_L ] };
	key <AC01> { [ a, A ] };
	key <AC02> { [ s, S ] };
	key <AC03> { [ d, D ] };
	key <AC04> { [ f, F ] };
	key <AC05> { [ g, G ] };
	key <AC06> { [ h, H ] };
	key <AC07> { [ j, J ] };
	key <AC08> { [ k, K ] };
	key <AC09> { [ l, L ] };
	key <AC10> { [ semicolon, colon ] };
	key <AC11> { [ apostrophe, quotedbl ] };
	key <TLDE> { [ grave, asciitilde ] };
	key <LFSH> { repeat = No, [ Shift_L ] };
	key <BKSL> { [ backslash, bar ] };
	key <AB01> { [ z, Z ] };
	key <AB02> { [ x, X ] };
	key <AB03> { [ c, C ] };
	key <AB04> { [ v, V ] };
	key <AB05> { [ b, B ] };
	key <AB06> { [ n, N ] };
	key <AB07> { [ m, M ] };
	key <AB08> { [ comma, less ] };
	key <AB09> { [ period, greater ] };
	key <AB10> { [ slash, question ] };
	key <RTSH> { repeat = No, [ Shift_R ] };
	key <KPMU> { [ KP_Multiply ] };
	key <LALT> { repeat = No, [ Alt_L ] };
	key <SPCE> { [ space ] };
	key <CAPS> { repeat = No, [ Caps_Lock ] };
	key <FK01> { [ F1 ] };
	key <FK02> { [ F2 ] };
	key <FK03> { [ F3 ] };
	key <FK04> { [ F4 ] };
	key <FK05> { [ F5 ] };
	key <FK06> { [ F6 ] };
	key <FK07> { [ F7 ] };
	key <FK08> { [ F8 ] };
	key <FK09> { [ F9 ] };
	key <FK10> { [ F10 ] };
	key <FK11> { [ F11 ] };
	key <FK12> { [ F12 ] };
	key <KPEN> { [ KP_Enter ] };
	key <RCTL> { repeat = No, [ Control_R ] };
	key <RALT> { repeat = No, [ Alt_R ] };
	key <HOME> { [ Home ] };
	key <UP> { [ Up ] };
	key <PGUP> { [ Prior ] };
	key <LEFT> { [ Left ] };
	key <RGHT> { [ Right ] };
	key <END> { [ End ] };
	key <DOWN> { [ Down ] };
	key <PGDN> { [ Next ] };
	key <INS> { [ Insert ] };
	key <DELE> { [ Delete ] };
	key <LWIN> { repeat = No, [ Super_L ] };
	key <RWIN> { repeat = No, [ Super_R ] };
	key <MENU> { [ Menu ] };
	modifier_map Shift { <LFSH>, <RTSH> };
	modifier_map Lock { <CAPS> };
	modifier_map Control { <LCTL>, <RCTL> };
	modifier_map Mod1 { <LALT>, <RALT> };
	modifier_map Mod4 { <LWIN>, <RWIN> };
};
};
"#;

/// The modifiers' bits, as the keymap has them (Shift, Lock, Control,
/// Mod1 for Alt).
pub const SHIFT: u32 = 1;
pub const LOCK: u32 = 2;
pub const CONTROL: u32 = 4;
pub const ALT: u32 = 8;
