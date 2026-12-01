/** Live XML source for Android VectorDrawable files while typing. */
import { isVectorDrawablePath } from "../fileKinds";
import { createLiveText } from "../liveText";

const live = createLiveText("viewers.vectorDrawableLive", isVectorDrawablePath);

export const useLiveVectorDrawable = live.useLive;
export const registerVectorDrawableLiveSource = live.register;
