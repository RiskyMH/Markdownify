# JNA resolves native library symbols and structure layout/field names by
# reflection at runtime. Obfuscating or stripping any of this breaks the
# Rust FFI boundary in release builds only (debug is not minified), so keep
# the whole library plus everything the core ABI touches by name.

# JNA itself (Callback proxies, Structure machinery, Native.load).
-keep class com.sun.jna.** { *; }
-keep interface com.sun.jna.** { *; }
# JNA's optional AWT integration is desktop-only; Android has no java.awt.
-dontwarn java.awt.**

# CoreLib method names ARE the exported C symbols JNA looks up.
-keep interface com.riskymh.markdownify.CoreLib { *; }

# C size_t wrapper used inside structures.
-keep class com.riskymh.markdownify.SizeT { *; }

# Every Md* structure (MdStr, MdBytes, MdEvent, MdBatch, MdFolderReport,
# MdFileClass, MdCapabilities, MdLayout): @FieldOrder strings name the
# fields, so all fields must survive with their names.
-keep class com.riskymh.markdownify.Md* extends com.sun.jna.Structure { *; }

# Callback interfaces are implemented by runtime proxies and invoked from
# native threads: HostFree-, Ocr-, Segment-, Transcriber-, PdfRender-,
# MediaMetadata- and EventCallback.
-keep interface com.riskymh.markdownify.*Callback { *; }
