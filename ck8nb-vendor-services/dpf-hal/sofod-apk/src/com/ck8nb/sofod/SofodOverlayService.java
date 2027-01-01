package com.ck8nb.sofod;

import android.accessibilityservice.AccessibilityService;
import android.content.Context;
import android.graphics.Canvas;
import android.graphics.Color;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import android.view.accessibility.AccessibilityEvent;

import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;

/**
 * Standalone zero-SystemUI-patch Black-Screen SOFOD Overlay for Tecno CK8nB.
 * Listens on 127.0.0.1:47321 for "SHOW" / "HIDE" UDP packets from dpf-hal and draws a
 * TYPE_ACCESSIBILITY_OVERLAY pure-black curtain with a bright white FOD circle at (540, 2137)
 * directly above the lockscreen so SOFOD never flashes the lockscreen.
 */
public class SofodOverlayService extends AccessibilityService {
    private static final String TAG = "Ck8nbSofodOverlay";
    private static final int UDP_PORT = 47321;
    // Exact CK8nB optical sensor location from persist.vendor.fingerprint.optical.sensorlocation=540::2137
    private static final float FOD_CX = 540f;
    private static final float FOD_CY = 2137f;
    private static final float FOD_RADIUS = 92f;
    private static final long AUTO_HIDE_MS = 1800L;

    private WindowManager wm;
    private SofodCurtainView curtainView;
    private WindowManager.LayoutParams lp;
    private Handler mainHandler;
    private volatile boolean running = false;
    private boolean attached = false;
    private DatagramSocket socket;
    private static volatile long recvAt = 0;

    private final Runnable autoHideTask = new Runnable() {
        @Override
        public void run() {
            hideCurtain();
        }
    };

    private static final class SofodCurtainView extends View {
        private final Paint circlePaint = new Paint(Paint.ANTI_ALIAS_FLAG);

        SofodCurtainView(Context ctx) {
            super(ctx);
            circlePaint.setColor(Color.WHITE);
            circlePaint.setStyle(Paint.Style.FILL);
        }

        @Override
        protected void onDraw(Canvas canvas) {
            long r = recvAt;
            if (r != 0) {
                recvAt = 0;
                Log.i(TAG, "curtain drawn " + (android.os.SystemClock.uptimeMillis() - r) + "ms after SHOW");
            }
            canvas.drawColor(Color.BLACK);
            canvas.drawCircle(FOD_CX, FOD_CY, FOD_RADIUS, circlePaint);
        }
    }

    @Override
    protected void onServiceConnected() {
        super.onServiceConnected();
        mainHandler = new Handler(Looper.getMainLooper());
        wm = (WindowManager) getSystemService(WINDOW_SERVICE);
        curtainView = new SofodCurtainView(this);
        curtainView.setVisibility(View.GONE);

        lp = new WindowManager.LayoutParams(
                WindowManager.LayoutParams.MATCH_PARENT,
                WindowManager.LayoutParams.MATCH_PARENT,
                WindowManager.LayoutParams.TYPE_ACCESSIBILITY_OVERLAY,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE
                        | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN
                        | WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS
                        | WindowManager.LayoutParams.FLAG_FULLSCREEN,
                PixelFormat.OPAQUE
        );
        lp.gravity = Gravity.TOP | Gravity.START;
        lp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;

        try {
            wm.addView(curtainView, lp);
            attached = true;
        } catch (Throwable t) {
            Log.e(TAG, "addView failed", t);
        }

        running = true;
        Thread t = new Thread(this::udpLoop, "ck8nb-sofod-udp");
        t.setPriority(Thread.MAX_PRIORITY);
        t.start();
        Log.i(TAG, "Ck8nbSofodOverlay active on 127.0.0.1:" + UDP_PORT);
    }

    private void udpLoop() {
        byte[] buf = new byte[32];
        try {
            socket = new DatagramSocket(UDP_PORT, InetAddress.getByName("127.0.0.1"));
            while (running) {
                DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                socket.receive(pkt);
                String msg = new String(pkt.getData(), 0, pkt.getLength()).trim();
                if ("SHOW".equals(msg)) {
                    recvAt = android.os.SystemClock.uptimeMillis();
                    mainHandler.post(this::showCurtain);
                } else if ("HIDE".equals(msg)) {
                    mainHandler.post(this::hideCurtain);
                }
            }
        } catch (Throwable t) {
            if (running) {
                Log.e(TAG, "udpLoop error", t);
            }
        }
    }

    private void showCurtain() {
        if (!attached || curtainView == null) return;
        mainHandler.removeCallbacks(autoHideTask);
        curtainView.setVisibility(View.VISIBLE);
        curtainView.invalidate();
        mainHandler.postDelayed(autoHideTask, AUTO_HIDE_MS);
    }

    private void hideCurtain() {
        if (!attached || curtainView == null) return;
        mainHandler.removeCallbacks(autoHideTask);
        curtainView.setVisibility(View.GONE);
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {
        // Not needed; driven directly by dpf-hal UDP packets for sub-millisecond latency.
    }

    @Override
    public void onInterrupt() {
        mainHandler.post(this::hideCurtain);
    }

    @Override
    public void onDestroy() {
        running = false;
        if (socket != null) {
            try { socket.close(); } catch (Throwable ignored) {}
        }
        if (attached && wm != null && curtainView != null) {
            try { wm.removeViewImmediate(curtainView); } catch (Throwable ignored) {}
            attached = false;
        }
        super.onDestroy();
    }
}
