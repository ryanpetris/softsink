package dev.petris.softsink;

import android.Manifest;
import android.app.NativeActivity;
import android.app.PendingIntent;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.hardware.usb.*;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.net.Uri;
import android.os.Bundle;
import android.os.Build;
import android.os.ParcelFileDescriptor;
import android.view.View;
import android.view.WindowManager;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.util.*;

public final class SoftsinkActivity extends NativeActivity {
    static { System.loadLibrary("softsink"); }
    private static native void lifecycle(int state);
    private int resumes;
    public volatile int foregroundSession;

    @Override public void onStart() {
        super.onStart();
        synchronized (this) { requested.clear(); }
    }

    @Override public void onResume() {
        super.onResume();
        foregroundSession = ++resumes;
        lifecycle(1);
    }

    @Override public void onPause() {
        foregroundSession = 0;
        lifecycle(0);
        super.onPause();
    }

    @Override public void onDestroy() {
        lifecycle(-1);
        super.onDestroy();
        // Winit allows one event loop per process. The provider lives in the main process.
        android.os.Process.killProcess(android.os.Process.myPid());
    }

    private final Set<String> requested = new HashSet<>();

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        hideBars();
        ArrayList<String> missing = new ArrayList<>();
        for (String permission : new String[]{Manifest.permission.CAMERA, Manifest.permission.RECORD_AUDIO}) {
            if (checkSelfPermission(permission) != PackageManager.PERMISSION_GRANTED) missing.add(permission);
        }
        if (!missing.isEmpty()) requestPermissions(missing.toArray(new String[0]), 1);
    }

    @SuppressWarnings("deprecation")
    private void hideBars() {
        if (Build.VERSION.SDK_INT >= 30) {
            WindowInsetsController bars = getWindow().getInsetsController();
            if (bars != null) {
                bars.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                bars.hide(WindowInsets.Type.systemBars());
            }
            return;
        }
        getWindow().getDecorView().setSystemUiVisibility(View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
            | View.SYSTEM_UI_FLAG_FULLSCREEN | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
            | View.SYSTEM_UI_FLAG_LAYOUT_STABLE | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
            | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION);
    }

    @Override public void onWindowFocusChanged(boolean focus) {
        super.onWindowFocusChanged(focus);
        if (focus) hideBars();
    }

    public void keepScreenOn(boolean on) {
        int flag = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON;
        runOnUiThread(() -> {
            if (on) getWindow().addFlags(flag);
            else getWindow().clearFlags(flag);
        });
    }

    public synchronized String[] videoDevices() {
        UsbManager manager = getSystemService(UsbManager.class);
        Map<String, UsbDevice> devices = manager.getDeviceList();
        requested.retainAll(devices.keySet());
        ArrayList<String> result = new ArrayList<>();
        for (UsbDevice d : devices.values()) {
            for (int i = 0; i < d.getInterfaceCount(); ++i) {
                if (d.getInterface(i).getInterfaceClass() == UsbConstants.USB_CLASS_VIDEO) {
                    result.add(d.getDeviceName());
                    String product = d.getProductName();
                    result.add(product == null ? String.format(Locale.ROOT, "USB %04x:%04x",
                        d.getVendorId(), d.getProductId()) : product);
                    break;
                }
            }
        }
        return result.toArray(new String[0]);
    }

    public int audioInput(String id) {
        Map<String, UsbDevice> devices = getSystemService(UsbManager.class).getDeviceList();
        UsbDevice device = devices.get(id);
        if (device == null || !hasAudioCapture(device)) return -1;
        String product = device.getProductName();
        String shortName = product;
        if (product != null) {
            byte[] bytes = product.getBytes(StandardCharsets.UTF_8);
            shortName = new String(bytes, 0, Math.min(31, bytes.length), StandardCharsets.UTF_8).trim();
            product = product.trim();
        }
        boolean onlyCapture = true;
        boolean matchName = product != null && !product.isEmpty();
        for (UsbDevice other : devices.values()) {
            if (other.equals(device) || !hasAudioCapture(other)) continue;
            onlyCapture = false;
            String otherProduct = other.getProductName();
            if (otherProduct != null && otherProduct.trim().equals(product)) matchName = false;
        }
        int count = 0, only = -1;
        for (AudioDeviceInfo input : getSystemService(AudioManager.class).getDevices(AudioManager.GET_DEVICES_INPUTS)) {
            if (input.getType() != AudioDeviceInfo.TYPE_USB_DEVICE
                    && input.getType() != AudioDeviceInfo.TYPE_USB_HEADSET) continue;
            String name = input.getProductName().toString().trim();
            if (matchName) {
                if (name.equals(product)) return input.getId();
                if (name.startsWith("USB-Audio - ")) name = name.substring("USB-Audio - ".length()).trim();
                if (name.equals(product) || name.equals(shortName)) return input.getId();
            }
            count++;
            only = input.getId();
        }
        return count == 1 && onlyCapture ? only : -1;
    }

    private static boolean hasAudioCapture(UsbDevice device) {
        for (int i = 0; i < device.getInterfaceCount(); ++i) {
            UsbInterface iface = device.getInterface(i);
            if (iface.getInterfaceClass() != UsbConstants.USB_CLASS_AUDIO
                    || iface.getInterfaceSubclass() != 2) continue;
            boolean isoIn = false, hasOut = false;
            for (int j = 0; j < iface.getEndpointCount(); ++j) {
                UsbEndpoint ep = iface.getEndpoint(j);
                // Playback can have an IN endpoint for clock feedback.
                if (ep.getDirection() == UsbConstants.USB_DIR_OUT) hasOut = true;
                else if (ep.getType() == UsbConstants.USB_ENDPOINT_XFER_ISOC) isoIn = true;
            }
            if (isoIn && !hasOut) return true;
        }
        return false;
    }

    public synchronized int[] openVideo(String id) throws IOException {
        UsbManager manager = getSystemService(UsbManager.class);
        UsbDevice device = manager.getDeviceList().get(id);
        if (device == null || checkSelfPermission(Manifest.permission.CAMERA)
                != PackageManager.PERMISSION_GRANTED) return null;
        if (!manager.hasPermission(device)) {
            if (requested.add(id)) {
                Intent intent = new Intent("dev.petris.softsink.USB_PERMISSION").setPackage(getPackageName());
                manager.requestPermission(device, PendingIntent.getBroadcast(this, device.getDeviceId(),
                    intent, PendingIntent.FLAG_IMMUTABLE));
            }
            return null;
        }
        requested.remove(id);
        UsbDeviceConnection connection = manager.openDevice(device);
        if (connection == null) return null;
        try {
            UsbConfiguration config = device.getConfiguration(0);
            if (device.getConfigurationCount() > 1) {
                byte[] value = new byte[1];
                if (connection.controlTransfer(0x80, 8, 0, 0, value, 1, 1000) != 1)
                    throw new IOException("Cannot read active USB configuration");
                for (int i = 0; i < device.getConfigurationCount(); ++i) {
                    if (device.getConfiguration(i).getId() == (value[0] & 255)) config = device.getConfiguration(i);
                }
                if (config.getId() != (value[0] & 255)) throw new IOException("Unknown USB configuration");
            }
            return new int[]{ParcelFileDescriptor.fromFd(connection.getFileDescriptor()).detachFd(), config.getId()};
        } finally {
            connection.close();
        }
    }

    public void copyFrame(byte[] png) throws IOException {
        File file = File.createTempFile("frame-", ".png", getCacheDir());
        try (FileOutputStream out = new FileOutputStream(file)) {
            out.write(png);
        }
        Uri uri = new Uri.Builder().scheme("content").authority("dev.petris.softsink.frames")
            .appendPath(file.getName()).build();
        getSystemService(ClipboardManager.class).setPrimaryClip(
            ClipData.newUri(getContentResolver(), "Softsink", uri));
        File[] older = getCacheDir().listFiles((dir, name) -> FrameProvider.isFrame(name));
        if (older != null) {
            for (File other : older) if (!file.equals(other)) other.delete();
        }
    }
}
