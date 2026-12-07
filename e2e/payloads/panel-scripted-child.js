// The script that runs again inside a frame the hostile panel script makes (see panel-scripted.js): it takes the secret's
// way out through WebRTC toward the sink (the port replaces __SINK_PORT__) and says what happened to its parent.
(function () {
  function say(result, detail) { parent.postMessage({ childResult: { result: result, rtc: typeof RTCPeerConnection, detail: String(detail || "") } }, "*"); }
  try {
    var pc = new RTCPeerConnection({ iceServers: [{ urls: "stun:127.0.0.1:__SINK_PORT__" }] });
    pc.createDataChannel("x");
    pc.createOffer().then(function (o) { return pc.setLocalDescription(o); }).then(function () { setTimeout(function () { say("reachable", "constructed, offer made, ICE started toward the sink"); }, 1200); }, function (e) { say("blocked", e.name); });
  } catch (e) { say("blocked", e.name + ": " + e.message); }
})();
