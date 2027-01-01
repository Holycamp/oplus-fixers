package vendor.oplus.hardware.display.MixLut3D;

@VintfStability
interface IMixLut3D {
  int set(int a, int b);
  int sencept(int a, int b, in int[] inData, out int[] outData);
  int getDisplayLut(int displayId);
}
