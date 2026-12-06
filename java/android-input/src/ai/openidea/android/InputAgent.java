package ai.openidea.android;

import android.hardware.input.InputManager;
import android.os.SystemClock;
import android.view.InputDevice;
import android.view.InputEvent;
import android.view.KeyCharacterMap;
import android.view.KeyEvent;
import android.view.MotionEvent;

import java.io.BufferedReader;
import java.io.InputStreamReader;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;

/**
 * Tiny persistent Android input injection daemon launched via `app_process` over ADB.
 *
 * Reads single-line commands on stdin and injects them directly via InputManager's Binder proxy
 * with sub-millisecond latency (eliminating per-event `app_process` VM startup overhead and
 * enabling real-time 60Hz touch dragging, 2-finger pinch-to-zoom, native mouse-wheel scrolling,
 * modifier key shortcuts, and Unicode/ASCII text input).
 *
 * Protocol (UTF-8, newline-delimited):
 *   d <x> <y>                       - Single-finger Touch ACTION_DOWN
 *   m <x> <y>                       - Single-finger Touch ACTION_MOVE
 *   u <x> <y>                       - Single-finger Touch ACTION_UP
 *   c <x> <y>                       - Single-finger Touch ACTION_CANCEL
 *   p <d|m|u|c> <x1> <y1> <x2> <y2> - Two-finger multi-touch pinch gesture
 *   w <x> <y> <v> <h>               - Mouse ACTION_SCROLL (AXIS_VSCROLL / AXIS_HSCROLL)
 *   k <keycode> [metaState]         - KeyEvent DOWN + UP (with optional KeyEvent metaState)
 *   t <text>                        - KeyCharacterMap ASCII or Unicode text injection
 *   q                               - Exit cleanly
 */
public final class InputAgent {
    private static final int INJECT_INPUT_EVENT_MODE_ASYNC = 0;

    private final Object inputManager;
    private final Method injectMethod;

    private final MotionEvent.PointerProperties[] touchProps = new MotionEvent.PointerProperties[1];
    private final MotionEvent.PointerCoords[] touchCoords = new MotionEvent.PointerCoords[1];
    private final MotionEvent.PointerProperties[] pinchProps = new MotionEvent.PointerProperties[2];
    private final MotionEvent.PointerCoords[] pinchCoords = new MotionEvent.PointerCoords[2];
    private final MotionEvent.PointerProperties[] mouseProps = new MotionEvent.PointerProperties[1];
    private final MotionEvent.PointerCoords[] mouseCoords = new MotionEvent.PointerCoords[1];

    private long touchDownTime = 0L;
    private long pinchDownTime = 0L;
    private KeyCharacterMap keyCharacterMap;

    private InputAgent(Object inputManager, Method injectMethod) {
        this.inputManager = inputManager;
        this.injectMethod = injectMethod;

        MotionEvent.PointerProperties tp = new MotionEvent.PointerProperties();
        tp.id = 0;
        tp.toolType = MotionEvent.TOOL_TYPE_FINGER;
        touchProps[0] = tp;
        touchCoords[0] = new MotionEvent.PointerCoords();

        for (int i = 0; i < 2; i++) {
            MotionEvent.PointerProperties pp = new MotionEvent.PointerProperties();
            pp.id = i;
            pp.toolType = MotionEvent.TOOL_TYPE_FINGER;
            pinchProps[i] = pp;
            pinchCoords[i] = new MotionEvent.PointerCoords();
        }

        MotionEvent.PointerProperties mp = new MotionEvent.PointerProperties();
        mp.id = 0;
        mp.toolType = MotionEvent.TOOL_TYPE_MOUSE;
        mouseProps[0] = mp;
        mouseCoords[0] = new MotionEvent.PointerCoords();
    }

    private static InputAgent create() throws Exception {
        // Android 14+ (API 34+) moved singleton injection to InputManagerGlobal.
        try {
            Class<?> globalCls = Class.forName("android.hardware.input.InputManagerGlobal");
            Object instance = globalCls.getMethod("getInstance").invoke(null);
            Method inject = globalCls.getMethod("injectInputEvent", InputEvent.class, int.class);
            if (instance != null) {
                return new InputAgent(instance, inject);
            }
        } catch (Throwable ignored) {
            // Fall through to Android 5-13 InputManager.
        }
        Method getInstance = InputManager.class.getMethod("getInstance");
        Object instance = getInstance.invoke(null);
        Method inject = InputManager.class.getMethod("injectInputEvent", InputEvent.class, int.class);
        if (instance == null) {
            throw new IllegalStateException("InputManager.getInstance() returned null");
        }
        return new InputAgent(instance, inject);
    }

    private void inject(InputEvent event) throws SecurityException {
        try {
            injectMethod.invoke(inputManager, event, INJECT_INPUT_EVENT_MODE_ASYNC);
        } catch (InvocationTargetException e) {
            Throwable cause = e.getCause();
            if (cause instanceof SecurityException) {
                throw (SecurityException) cause;
            }
        } catch (Throwable ignored) {
            // Ignore transient reflection failures on individual events.
        }
    }

    private void injectTouch(int action, float x, float y) {
        long now = SystemClock.uptimeMillis();
        if (action == MotionEvent.ACTION_DOWN) {
            touchDownTime = now;
        } else if (touchDownTime == 0L) {
            if (action == MotionEvent.ACTION_CANCEL) {
                return;
            }
            touchDownTime = now;
            if (action == MotionEvent.ACTION_MOVE) {
                action = MotionEvent.ACTION_DOWN;
            }
        }

        long downTime = touchDownTime;
        boolean ending = (action == MotionEvent.ACTION_UP || action == MotionEvent.ACTION_CANCEL);
        if (ending) {
            touchDownTime = 0L;
        }

        MotionEvent.PointerCoords c = touchCoords[0];
        c.clear();
        c.x = x;
        c.y = y;
        c.pressure = ending ? 0.0f : 1.0f;
        c.size = 1.0f;

        MotionEvent ev = MotionEvent.obtain(
                downTime,
                now,
                action,
                1,
                touchProps,
                touchCoords,
                0,
                0,
                1.0f,
                1.0f,
                0,
                0,
                InputDevice.SOURCE_TOUCHSCREEN,
                0);
        try {
            inject(ev);
        } finally {
            ev.recycle();
        }
    }

    private void setPinchCoords(float x1, float y1, float p1, float x2, float y2, float p2) {
        MotionEvent.PointerCoords c0 = pinchCoords[0];
        c0.clear();
        c0.x = x1;
        c0.y = y1;
        c0.pressure = p1;
        c0.size = 1.0f;

        MotionEvent.PointerCoords c1 = pinchCoords[1];
        c1.clear();
        c1.x = x2;
        c1.y = y2;
        c1.pressure = p2;
        c1.size = 1.0f;
    }

    private void obtainAndInjectTouch(long downTime, long now, int action, int pointerCount) {
        MotionEvent ev = MotionEvent.obtain(
                downTime,
                now,
                action,
                pointerCount,
                pinchProps,
                pinchCoords,
                0,
                0,
                1.0f,
                1.0f,
                0,
                0,
                InputDevice.SOURCE_TOUCHSCREEN,
                0);
        try {
            inject(ev);
        } finally {
            ev.recycle();
        }
    }

    private void injectPinch(char phase, float x1, float y1, float x2, float y2) {
        long now = SystemClock.uptimeMillis();
        if (phase == 'd' || (phase == 'm' && pinchDownTime == 0L)) {
            pinchDownTime = now;
            setPinchCoords(x1, y1, 1.0f, x2, y2, 1.0f);
            obtainAndInjectTouch(pinchDownTime, now, MotionEvent.ACTION_DOWN, 1);
            int pointerDown = MotionEvent.ACTION_POINTER_DOWN | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT);
            obtainAndInjectTouch(pinchDownTime, now, pointerDown, 2);
            return;
        }
        if (pinchDownTime == 0L) {
            return;
        }
        long dt = pinchDownTime;
        if (phase == 'm') {
            setPinchCoords(x1, y1, 1.0f, x2, y2, 1.0f);
            obtainAndInjectTouch(dt, now, MotionEvent.ACTION_MOVE, 2);
        } else if (phase == 'u') {
            pinchDownTime = 0L;
            setPinchCoords(x1, y1, 1.0f, x2, y2, 0.0f);
            int pointerUp = MotionEvent.ACTION_POINTER_UP | (1 << MotionEvent.ACTION_POINTER_INDEX_SHIFT);
            obtainAndInjectTouch(dt, now, pointerUp, 2);
            setPinchCoords(x1, y1, 0.0f, x2, y2, 0.0f);
            obtainAndInjectTouch(dt, now, MotionEvent.ACTION_UP, 1);
        } else if (phase == 'c') {
            pinchDownTime = 0L;
            setPinchCoords(x1, y1, 0.0f, x2, y2, 0.0f);
            obtainAndInjectTouch(dt, now, MotionEvent.ACTION_CANCEL, 2);
        }
    }

    private void injectScroll(float x, float y, float vscroll, float hscroll) {
        long now = SystemClock.uptimeMillis();
        MotionEvent.PointerCoords c = mouseCoords[0];
        c.clear();
        c.x = x;
        c.y = y;
        c.setAxisValue(MotionEvent.AXIS_VSCROLL, vscroll);
        c.setAxisValue(MotionEvent.AXIS_HSCROLL, hscroll);

        MotionEvent ev = MotionEvent.obtain(
                now,
                now,
                MotionEvent.ACTION_SCROLL,
                1,
                mouseProps,
                mouseCoords,
                0,
                0,
                1.0f,
                1.0f,
                0,
                0,
                InputDevice.SOURCE_MOUSE,
                0);
        try {
            inject(ev);
        } finally {
            ev.recycle();
        }
    }

    private void injectKey(int keycode, int metaState) {
        long now = SystemClock.uptimeMillis();
        KeyEvent down = new KeyEvent(
                now, now, KeyEvent.ACTION_DOWN, keycode, 0, metaState,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
        KeyEvent up = new KeyEvent(
                now, now, KeyEvent.ACTION_UP, keycode, 0, metaState,
                KeyCharacterMap.VIRTUAL_KEYBOARD, 0, 0, InputDevice.SOURCE_KEYBOARD);
        inject(down);
        inject(up);
    }

    @SuppressWarnings("deprecation")
    private void injectText(String text) {
        if (text.isEmpty()) {
            return;
        }
        if (keyCharacterMap == null) {
            keyCharacterMap = KeyCharacterMap.load(KeyCharacterMap.VIRTUAL_KEYBOARD);
        }
        KeyEvent[] events = keyCharacterMap.getEvents(text.toCharArray());
        if (events != null) {
            for (KeyEvent ev : events) {
                inject(ev);
            }
            return;
        }
        // Fallback for non-ASCII / CJK / Unicode strings via ACTION_MULTIPLE character KeyEvent.
        long now = SystemClock.uptimeMillis();
        KeyEvent unicode = new KeyEvent(now, text, KeyCharacterMap.VIRTUAL_KEYBOARD, 0);
        inject(unicode);
    }

    private boolean handleLine(String line) {
        if (line.isEmpty()) {
            return true;
        }
        char cmd = line.charAt(0);
        if (cmd == 'q') {
            return false;
        }
        if (cmd == 't') {
            if (line.length() > 2 && line.charAt(1) == ' ') {
                injectText(line.substring(2));
            }
            return true;
        }
        String[] parts = line.split(" ");
        try {
            switch (cmd) {
                case 'd':
                    if (parts.length >= 3) {
                        injectTouch(MotionEvent.ACTION_DOWN, Float.parseFloat(parts[1]), Float.parseFloat(parts[2]));
                    }
                    break;
                case 'm':
                    if (parts.length >= 3) {
                        injectTouch(MotionEvent.ACTION_MOVE, Float.parseFloat(parts[1]), Float.parseFloat(parts[2]));
                    }
                    break;
                case 'u':
                    if (parts.length >= 3) {
                        injectTouch(MotionEvent.ACTION_UP, Float.parseFloat(parts[1]), Float.parseFloat(parts[2]));
                    }
                    break;
                case 'c':
                    if (parts.length >= 3) {
                        injectTouch(MotionEvent.ACTION_CANCEL, Float.parseFloat(parts[1]), Float.parseFloat(parts[2]));
                    }
                    break;
                case 'p':
                    if (parts.length >= 6 && parts[1].length() == 1) {
                        injectPinch(
                                parts[1].charAt(0),
                                Float.parseFloat(parts[2]),
                                Float.parseFloat(parts[3]),
                                Float.parseFloat(parts[4]),
                                Float.parseFloat(parts[5]));
                    }
                    break;
                case 'w':
                    if (parts.length >= 5) {
                        injectScroll(
                                Float.parseFloat(parts[1]),
                                Float.parseFloat(parts[2]),
                                Float.parseFloat(parts[3]),
                                Float.parseFloat(parts[4]));
                    }
                    break;
                case 'k':
                    if (parts.length >= 2) {
                        int meta = parts.length >= 3 ? Integer.parseInt(parts[2]) : 0;
                        injectKey(Integer.parseInt(parts[1]), meta);
                    }
                    break;
                default:
                    break;
            }
        } catch (NumberFormatException ignored) {
            // Ignore malformed numeric arguments.
        }
        return true;
    }

    public static void main(String[] args) {
        InputAgent agent;
        try {
            agent = create();
        } catch (Throwable t) {
            System.out.println("ERR:INIT:" + t.getClass().getSimpleName());
            System.out.flush();
            System.exit(1);
            return;
        }

        System.out.println("READY");
        System.out.flush();

        try (BufferedReader reader = new BufferedReader(new InputStreamReader(System.in, StandardCharsets.UTF_8))) {
            String line;
            while ((line = reader.readLine()) != null) {
                if (!agent.handleLine(line)) {
                    break;
                }
            }
        } catch (SecurityException se) {
            System.out.println("ERR:SECURITY");
            System.out.flush();
            System.exit(2);
        } catch (Throwable ignored) {
            // Exit cleanly on broken stdin pipe.
        }
    }
}
