# Backup: the ring-and-sticks icon

A kept alternative to the current NyPi icon: a ring round the orange spark, with three short sticks
of shine off its upper right (straight up, at 45°, and level), set clear of the ring.

`make-icon.swift` here is the generator as it was for this mark. To bring the mark back, copy it over
`scripts/make-icon.swift` and run `swift scripts/make-icon.swift` from the repository root. It also
sets NyPi.app's menu-bar attention dot at the level stick: `Badge` there and `badge` in
`apps/macos/StatusItem.swift` must agree.
