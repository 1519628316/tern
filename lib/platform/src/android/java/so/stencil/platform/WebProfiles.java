package so.stencil.platform;

import android.util.AndroidRuntimeException;
import android.webkit.WebView;
import androidx.webkit.Profile;
import androidx.webkit.ProfileStore;
import androidx.webkit.WebStorageCompat;
import androidx.webkit.WebViewCompat;
import androidx.webkit.WebViewFeature;
import java.util.UUID;

/** Android WebView profiles. All operations run on the UI thread. */
final class WebProfiles {
    private static final String TEMPORARY = "stencil-temporary-";
    private static final String NAMED = "stencil-named-";

    private WebProfiles() {}

    // Null selects the user's default store. Never interpret a script-supplied
    // name as a provider profile name, even if it looks like a temporary one.
    static String name(String store, boolean temporary) {
        if (temporary) return TEMPORARY + UUID.randomUUID();
        return store == null ? null : NAMED + store;
    }

    static boolean attach(WebView view, String name) {
        if (name == null) return true;
        if (!WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) return false;
        WebViewCompat.setProfile(view, name);
        return true;
    }

    // Run before the first page of a new process, even on launches without
    // embeds. A provider can retain a destroyed view's profile until exit.
    static void onStartup() {
        try {
            if (WebView.getCurrentWebViewPackage() == null
                    || !WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) return;
            ProfileStore store = ProfileStore.getInstance();
            for (String old : store.getAllProfileNames()) {
                if (old.startsWith(TEMPORARY)) store.deleteProfile(old);
            }
        } catch (AndroidRuntimeException | UnsupportedOperationException unavailable) {
            // A missing provider must not prevent the terminal from starting.
        }
    }

    // NativeActivity may exit the process from super.onDestroy(). Do not post
    // deletion to the next main-loop turn. Retry retained profiles next launch.
    static void close(String name) {
        if (name == null || !name.startsWith(TEMPORARY)) return;
        try {
            ProfileStore.getInstance().deleteProfile(name);
        } catch (IllegalStateException retained) {
            clear(name, null);
        }
    }

    static void clear(String name, Runnable done) {
        if (!WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)) return;
        Profile profile = ProfileStore.getInstance().getProfile(name);
        if (profile == null) return;
        if (WebViewFeature.isFeatureSupported(WebViewFeature.DELETE_BROWSING_DATA)) {
            WebStorageCompat.deleteBrowsingData(profile.getWebStorage(), () -> {
                if (done != null) done.run();
            });
        } else {
            profile.getWebStorage().deleteAllData();
            profile.getCookieManager().removeAllCookies(removed -> {
                if (done != null) done.run();
            });
        }
    }
}
