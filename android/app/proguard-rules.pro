# Keep RustLink wire protocol models & kotlinx.serialization serializers
-keepattributes *Annotation*, InnerClasses
-keep class io.rustlink.android.protocol.** { *; }
-keepclassmembers class io.rustlink.android.protocol.** {
    *** Companion;
}
-keepclasseswithmembers class io.rustlink.android.protocol.** {
    kotlinx.serialization.KSerializer serializer(...);
}

# CameraX reflective provider & lifecycle factories
-keep class androidx.camera.camera2.** { *; }
-keep class * implements androidx.camera.core.CameraXConfig$Provider { *; }

# BouncyCastle TLS 1.3 + Ed25519 lightweight crypto
-keep class org.bouncycastle.crypto.** { *; }
-keep class org.bouncycastle.tls.** { *; }
-keep class org.bouncycastle.asn1.** { *; }
-dontwarn org.bouncycastle.**
-dontwarn javax.naming.**
-dontwarn java.lang.management.**
