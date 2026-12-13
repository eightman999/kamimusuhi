"""Map the archive's PSD slots to equivalent controls in the registered character.

These are styling correspondences, not an assertion that an unmodified source
sprite was used at the same scale. Exact layer provenance is recorded in rig.json.
"""

EXPRESSIONS = {
    "Default": "neutral", "Jito": "jitome", "Smile": "happy",
    "Wink": "wink", "Surprised": "surprised", "Sleepy": "sleepy",
}
ACCESSORIES = {
    "Cyan_Gem_Drop_Earrings": ("earrings", "gem"),
    "Silver_Triple_Piercings": ("cuff", "yes"),
    "Sakura_Earrings": ("earrings", "sakura"),
    "Black_Ribbon_Earrings": ("earrings", "ribbon"),
    "Choker_White": ("choker", "white"), "Choker_Red": ("choker", "red"),
    "Hairpin_Gold": ("pin", "gold"), "Hairpin_Red": ("pin", "red"),
    "Crystal_Cyan": ("fx", "cyan"), "Crystal_Pink": ("fx", "pink"),
    "Crystal_Purple": ("fx", "purple"),
}
POSES = {
    "Relaxed": "down", "Hand_on_Hip": "hip", "Peace_Sign": "peace",
    "Waving": "wave", "Pointing": "point",
}
STAGE = {
    "Backdrop_Ring": ("halo", "tech"), "Crystal_Cluster": ("ore", "yes"),
    "Holo_Panels": ("panels", "yes"), "Grid_Floor": ("grid", "yes"),
    "Sakura_Petals": ("petals", "yes"), "Tablet": ("prop", "tablet"),
    "Book": ("prop", "book"), "Teacup": ("prop", "tea"),
    "Microphone": ("prop", "mic"), "Folding_Fan": ("prop", "fan"),
    "Smartphone": ("prop", "phone"),
}
HAIR = {
    "Default_Long": "long", "Twin_Tails": "twin", "Ponytail": "pony",
    "Short_Bob": "bob", "Hime_Cut": "hime",
}
TABS = {"expression": "表情", "outfit": "衣装", "style": "髪・装飾",
        "pose": "ポーズ", "stage": "舞台"}


def trial(tab, camera="bust", *, expression=None, outfit=None, **choice):
    result = {"tab": tab, "camera": camera, "choice": choice}
    if expression:
        result["expressions"] = expression
    if outfit:
        result["outfits"] = outfit
    return result


def binding(source_id):
    n, name = source_id.split("_", 1)
    n = int(n)
    if n == 0:
        return trial("stage", halo="ring")
    if n == 1:
        return trial("style", hair="long")
    if n == 2:
        if name.startswith("Arm_"):
            return trial("pose", **{"arm" + name[-1]: "rest"})
        return trial("outfit", "full" if name == "Skirt" else "bust", outfit="miko")
    if n == 3:
        return trial("expression", "face", expression="neutral")
    if n == 4:
        return trial("style", "face", fringe="sweep", ears="yes")
    if n == 5:
        key, val = {"Glasses": ("glasses", "silver"), "Hairpin": ("pin", "silver"),
                    "Choker": ("choker", "black"), "Crystal": ("fx", "cyan")}[name]
        return trial("stage" if key == "fx" else "style", **{key: val})
    if n in (6, 16, 17):
        return trial("expression", "face", expression=EXPRESSIONS[name[5:]],
                     skin={6: "normal", 16: "tan", 17: "deep"}[n])
    if n == 7:
        return trial("expression", "face", mouth=name[6:].lower())
    if n in (8, 9, 10):
        return trial("outfit", "face" if name == "Face_Base" else "bust",
                     skin={8: "winter", 9: "tan", 10: "deep"}[n])
    if n == 11:
        key, val = ACCESSORIES[name]
        return trial("stage" if key == "fx" else "style",
                     "bust" if key in ("fx", "choker") else "face", **{key: val})
    if n in (12, 13, 14, 19, 20):
        look = {12: "indigo", 13: "crimson", 14: "summer", 19: "school", 20: "street"}[n]
        return trial("outfit", "full", outfit=look,
                     tights={14: "white", 20: "black"}.get(n, "none"))
    if n == 15:
        return trial("outfit", fit={"Small": "slim", "Standard": "normal", "Large": "full"}[name[6:]])
    if n == 18:
        if name == "Heart_Hands":
            return trial("pose", armR="heart", armL="heart")
        pose, side = name.split("_Arm_")
        return trial("pose", "full", **{"arm" + side: POSES[pose]})
    if n == 21:
        if name.startswith("Bare_Arm"):
            return trial("outfit", "full", sleeve="bare", **{"arm" + name[-1]: "down"})
        return trial("outfit", outfit={"Torso_Standard": "miko", "Torso_Swim": "aqua",
                                       "Torso_Off-Shoulder": "off"}[name])
    if n == 22:
        return trial("pose", "full", leg={"Standing": "stand", "Crossed": "cross",
                     "Walking": "walk", "Leg_Up": "up", "Sitting": "sit"}[name])
    if n == 23:
        key, val = STAGE[name]
        return trial("stage", "full" if key in ("grid", "ore") else "bust", **{key: val})
    if n == 24:
        style = HAIR[name.rsplit("_", 2)[0]]
        return trial("style", hair=style, fringe="straight" if style == "hime" else "sweep")
    raise ValueError(source_id)
