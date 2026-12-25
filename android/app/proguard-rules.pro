# JNA and UniFFI bindings
-keep class com.sun.jna.** { *; }
-keep class * implements com.sun.jna.** { *; }
-keepclassmembers class * extends com.sun.jna.Structure {
    public <fields>;
    public <init>(...);
}
-keep class io.github.fariszr.wisp.engine.** { *; }
-keep class io.github.fariszr.wisp.Native {
    public static native <methods>;
    native <methods>;
}
-dontwarn com.sun.jna.**
-dontwarn java.awt.**
