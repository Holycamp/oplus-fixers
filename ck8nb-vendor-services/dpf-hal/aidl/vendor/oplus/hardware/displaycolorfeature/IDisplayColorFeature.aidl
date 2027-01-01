package vendor.oplus.hardware.displaycolorfeature;

@VintfStability
interface IDisplayColorFeature {
  int getDisplayColorFeatureValue(int featureType, out int[] values);
  int setDisplayColorFeatureValue(int featureType, in int[] values);
}
