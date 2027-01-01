package com.gentv.tv;

import org.junit.Test;
import static org.junit.Assert.*;

public class TvCloudSchemeTest {
    @Test public void plainHttpOnlyForTheSelfHostedOrigin() {
        String local = "http://192.168.1.10:18765/tv/";
        assertTrue(TvCloud.schemeAllowed(local, local + "wallpapers/a.jpg"));
        assertFalse(TvCloud.schemeAllowed(local, "http://192.168.1.11:18765/tv/wallpapers/a.jpg"));
        assertFalse(TvCloud.schemeAllowed(local, "http://192.168.1.10:18766/tv/wallpapers/a.jpg"));
        assertFalse(TvCloud.schemeAllowed("https://api.example.com/tv/", "http://api.example.com/tv/wallpapers/a.jpg"));
        assertTrue(TvCloud.schemeAllowed("https://api.example.com/tv/", "https://api.example.com/tv/wallpapers/a.jpg"));
        assertFalse(TvCloud.schemeAllowed(local, "file:///etc/passwd"));
    }
}
