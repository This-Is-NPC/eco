import QtQuick
import QtTest
import "../../overlay/Eco/Core/draft.js" as Draft

// The settings draft saves with no model registered and no default chosen; a
// default it names is a registered model of its type.
TestCase {
  name: "Draft"

  function draft(models, transcriber, assistant) {
    return { participants: [], secrets: [], providers: [{ name: "stt", base_url: "http://stt" }, { name: "llm", base_url: "http://llm" }],
      models: models, contexts: [], actions: [], kinds: ["meeting"],
      stt: { model: transcriber, language: "auto", languages: ["auto"] }, llm: { model: assistant } }
  }

  readonly property var registered: [
    { name: "w", type: "transcription", provider: "stt", model: "whisper-1" },
    { name: "m", type: "chat", provider: "llm", model: "m" }
  ]

  function paths(d) {
    return Draft.problems(d).map(found => found.path)
  }

  // An interface switch left out of the saved config is off; one saved true is on.
  function test_interface_switches_default_to_off() {
    const d = draft([], "", "")
    d.ui = { notifications: true }
    verify(Draft.interfaceOn(d, "notifications"))
    verify(!Draft.interfaceOn(d, "detect_calls"))
    verify(!Draft.interfaceOn({}, "detect_calls"))
  }

  function test_no_models_and_no_defaults_save() {
    compare(paths(draft([], "", "")), [])
  }

  function test_no_default_chosen_saves() {
    compare(paths(draft(registered, "", "")), [])
  }

  function test_registered_defaults_save() {
    compare(paths(draft(registered, "w", "m")), [])
  }

  function test_a_default_naming_no_model_of_its_type_does_not_save() {
    compare(paths(draft(registered, "m", "w")), ["stt.model", "llm.model"])
    compare(paths(draft([], "gone", "gone")), ["stt.model", "llm.model"])
  }

  function test_a_new_model_starts_from_the_provider_of_the_last_one_of_its_type() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "", "")
    compare(Draft.provider(d, "chat"), "llm")
    compare(Draft.provider(draft([], "", ""), "chat"), "")
    Draft.retype(d, 0, "chat")
    compare(d.models[0], { name: "w", type: "chat", provider: "stt", model: "whisper-1" })
  }

  // Models, providers and secrets are listed and used as the draft holds them, none from elsewhere.
  function test_the_lists_hold_only_what_the_draft_holds() {
    const d = draft([], "", "")
    compare(Draft.named(d, "chat"), [])
    verify(!Draft.chats(d))
    compare(paths(draft([], "nova", "gpt")), ["stt.model", "llm.model"])
    compare(Draft.users(d, "gpt"), [])
    compare(Draft.listed(d, "providers"), ["stt", "llm"])
    compare(Draft.listed(d, "secrets"), [])
    compare(Draft.referrers(d, "providers", "stt"), [])
  }

  function test_a_model_needs_a_listed_provider_and_a_provider_a_listed_secret() {
    const d = draft([{ name: "a", type: "chat", provider: "gone", model: "x" }, { name: "b", type: "chat", provider: "stt", model: "x" }], "", "")
    d.secrets.push({ name: "k", env: "KEY" })
    d.providers.push({ name: "p", base_url: "http://p", secret: "gone" }, { name: "q", base_url: " ", secret: "k" })
    compare(paths(d), ["providers.2.secret", "providers.3.base_url", "models.0.provider"])
  }

  // The on-device transcriber reaches no service: its provider carries no
  // secret, and it serves transcription models only.
  function test_a_local_provider_needs_no_secret_and_only_transcribes() {
    const d = draft([{ name: "w", type: "transcription", provider: "on-device", model: "whisper-base" }], "", "")
    d.secrets.push({ name: "k", env: "KEY" })
    d.providers.push({ name: "on-device", base_url: "local/" })
    compare(paths(d), [])
    d.providers[2].secret = "k"
    compare(paths(d), ["providers.2.secret"])
    d.providers[2].secret = undefined
    d.models[0].type = "chat"
    compare(paths(d), ["models.0.provider"])
  }

  function test_a_secret_has_exactly_one_reference() {
    const d = draft([], "", "")
    d.secrets = [{ name: "a", env: "KEY" }, { name: "b", env: "" }, { name: "c", env: "K", omapass: "x" }, { name: "d", credential: "a b" },
      { name: "e", omapass: "acct" }]
    compare(paths(d), ["secrets.1.source", "secrets.2.source", "secrets.3.source"])
  }

  // What names a secret or provider follows its typed name, never an empty or another item's.
  function test_renaming_a_secret_or_provider_renames_what_names_it() {
    const d = draft([{ name: "a", type: "chat", provider: "llm", model: "x" }], "", "")
    d.secrets = [{ name: "k", env: "KEY" }, { name: "j", env: "J" }]
    d.providers[1].secret = "k"
    compare(Draft.renameItem(d, "secrets", 0, "key2", "k"), "key2")
    compare(d.providers[1].secret, "key2")
    compare(Draft.renameItem(d, "secrets", 0, "j", "key2"), "key2")
    compare(Draft.renameItem(d, "secrets", 0, "", "key2"), "key2")
    compare(Draft.renameItem(d, "providers", 1, "remote", "llm"), "remote")
    compare(d.models[0].provider, "remote")
    compare(Draft.referrers(d, "secrets", "key2"), ["remote"])
    compare(Draft.referrers(d, "providers", "remote"), ["a"])
  }

  function test_what_uses_a_secret_or_provider_is_what_the_draft_names() {
    const d = draft([{ name: "gpt", type: "chat", provider: "OPENROUTER", model: "x" }], "", "gpt")
    d.secrets = [{ name: "OPENROUTER", env: "OPENROUTER_API_KEY" }]
    d.providers.push({ name: "OPENROUTER", base_url: "https://openrouter.ai/api/v1", secret: "OPENROUTER" })
    compare(Draft.referrers(d, "providers", "OPENROUTER"), ["gpt"])
    compare(Draft.referrers(d, "secrets", "OPENROUTER"), ["OPENROUTER"])
    compare(Draft.users(d, "gpt").map(use => use.role), ["assistant", "translation", "kind"])
  }

  // With nothing registered, a model just added and not yet named serves nothing,
  // so its type can still be chosen.
  function test_a_nameless_model_serves_nothing() {
    const d = draft([{ name: "", type: "chat", provider: "llm", model: "" }], "", "")
    verify(!Draft.serves(d, d.models[0], "chat", "", null))
    verify(!Draft.serves(d, d.models[0], "chat", "meeting", null))
    verify(!Draft.serves(d, d.models[0], "translation", "", null))
    const named = draft(registered, "w", "m")
    verify(Draft.serves(named, named.models[1], "chat", "meeting", null))
  }

  function test_naming_a_new_model_makes_it_no_default() {
    const d = draft([{ name: "", type: "transcription", provider: "stt", model: "" }], "", "")
    compare(Draft.rename(d, 0, "w", ""), "w")
    compare([d.models[0].name, d.stt.model, d.llm.model], ["w", "", ""])
  }

  function test_renaming_a_model_renames_what_names_it() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "w", "m")
    d.actions = [{ name: "probe", model: "m" }, { name: "ask" }]
    d.translation = { model: "m" }
    compare(Draft.rename(d, 1, "fast", "m"), "fast")
    compare([d.llm.model, d.stt.model, d.translation.model, d.actions[0].model, d.actions[1].model], ["fast", "w", "fast", "fast", undefined])
  }

  // Typed a letter at a time, the name what names the model follows is never
  // empty and never another model's: cleared, it is kept; passing through
  // another model's name, neither model's users move.
  function test_a_model_renamed_as_typed_keeps_its_users_and_takes_none() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "w", "m")
    d.models.push({ name: "x", type: "chat", provider: "llm", model: "x" })
    d.actions = [{ name: "probe", model: "m" }, { name: "other", model: "x" }]
    let following = "m"
    for (const text of ["", "x", "x2"])
      following = Draft.rename(d, 1, text, following)
    compare([following, d.models[1].name, d.llm.model, d.actions[0].model, d.actions[1].model], ["x2", "x2", "x2", "x2", "x"])
    compare(Draft.rename(d, 1, " ", following), "x2")
    compare(d.llm.model, "x2")
  }

  // A model's users name what answers with it, as the daemon picks it: the
  // defaults, the reviewer, the skills naming it and each kind once, with its uses.
  function test_the_users_of_a_model_are_what_answers_with_it() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "w", "m")
    d.kinds = ["meeting", "talk"]
    d.models.push({ name: "x", type: "chat", provider: "llm", model: "x", kinds: ["talk"] })
    d.actions = [{ name: "probe", model: "m" }, { name: "ask" }]
    d.reviewer = { enabled: true, model: "m" }
    compare(Draft.users(d, "m"), [{ role: "assistant" }, { role: "translation" }, { role: "reviewer" },
      { role: "skill", action: "probe" }, { role: "kind", kind: "meeting", uses: ["chat", "translation"] },
      { role: "kind", kind: "talk", uses: ["translation"] }])
    compare(Draft.users(d, "x"), [{ role: "kind", kind: "talk", uses: ["chat"] }])
    compare(Draft.users(d, "w"), [{ role: "transcriber" }, { role: "kind", kind: "meeting", uses: ["transcription"] },
      { role: "kind", kind: "talk", uses: ["transcription"] }])
    compare(Draft.users(d, ""), [])
    compare(Draft.users(d, "gone"), [])
    d.reviewer.enabled = false
    compare(Draft.users(d, "m")[2], { role: "reviewer" })
  }

  // The roles left empty show the model the daemon picked, marked automatic;
  // a role the user chose keeps its own, and the draft itself stays empty.
  function test_the_automatic_defaults_are_shown_not_saved() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "", "")
    d.llm.model = "m"
    const picked = { transcription: "w", chat: "m", translation: "m", review: "m",
      automatic: ["transcription", "translation", "review"] }
    const shown = Draft.resolved(d, picked)
    compare(shown.automatic, ["transcription", "translation", "review"])
    compare([shown.draft.stt.model, shown.draft.translation.model, shown.draft.reviewer.model, shown.draft.reviewer.enabled], ["w", "m", "m", false])
    compare(Draft.defaults(shown.draft, "m").map(entry => entry.use), ["chat", "translation", "review"])
    compare([d.stt.model, d.translation, d.reviewer], ["", undefined, undefined])
    d.translation = { model: "m" }
    compare(Draft.resolved(d, picked).automatic, ["transcription", "review"])
  }

  // A model's defaults are what it answers when nothing more specific picks a
  // model; translation follows the chat default until one of its own is set.
  function test_a_model_is_made_the_default_for_each_use() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "", "")
    d.models.push({ name: "x", type: "chat", provider: "llm", model: "x" })
    compare(Draft.defaults(d, "m"), [])
    Draft.makeDefault(d, "chat", "m")
    compare(d.llm.model, "m")
    compare(Draft.defaults(d, "m"), [{ use: "chat", inherited: false }, { use: "translation", inherited: true }])
    Draft.makeDefault(d, "translation", "x")
    compare(d.translation, { model: "x" })
    compare(Draft.defaults(d, "m"), [{ use: "chat", inherited: false }])
    compare(Draft.defaults(d, "x"), [{ use: "translation", inherited: false }])
    Draft.makeDefault(d, "translation", "m")
    compare(Draft.defaults(d, "m"), [{ use: "chat", inherited: false }, { use: "translation", inherited: false }])
    Draft.makeDefault(d, "transcription", "w")
    compare([d.stt.model, Draft.defaults(d, "w")], ["w", [{ use: "transcription", inherited: false }]])
    compare(Draft.problems(d), [])
  }

  // The reviewer's model is a default too: made one, review stays as it was.
  function test_a_model_is_made_the_default_for_review() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "", "m")
    d.models.push({ name: "x", type: "chat", provider: "llm", model: "x" })
    Draft.makeDefault(d, "review", "x")
    compare(d.reviewer.enabled, false)
    compare(d.reviewer.model, "x")
    compare(Draft.defaults(d, "x"), [{ use: "review", inherited: false }])
    d.reviewer.enabled = true
    Draft.makeDefault(d, "review", "m")
    compare([d.reviewer.enabled, d.reviewer.model], [true, "m"])
    compare(Draft.defaults(d, "x"), [])
    compare(Draft.defaults(d, "m"), [{ use: "chat", inherited: false }, { use: "translation", inherited: true }, { use: "review", inherited: false }])
    compare(Draft.problems(d), [])
  }

  function test_a_renamed_kind_follows_into_models_and_slots() {
    const d = draft([{ name: "m", type: "chat", provider: "llm", model: "m", kinds: ["meeting", "talk"], translates: ["talk"] }], "", "m")
    d.contexts = [{ name: "notes", kinds: ["talk"] }]
    Draft.followKind(d, "talk", "chat")
    compare([d.models[0].kinds, d.models[0].translates, d.contexts[0].kinds], [["meeting", "chat"], ["chat"], ["chat"]])
    Draft.followKind(d, "chat", null)
    compare([d.models[0].kinds, d.models[0].translates, d.contexts[0].kinds], [["meeting"], undefined, []])
  }

  function test_a_draft_is_saved_trimmed_and_serving_only_its_kinds() {
    const d = draft([{ name: " m ", type: "chat", provider: "llm", model: " id ", kinds: ["meeting", "gone"], translates: ["gone"] }], " w ", " m ")
    d.participants = [{ name: " Ana " }]
    d.kinds = [" meeting "]
    d.stt.languages = [" EN "]
    d.stt.vocabulary = [" Kubernetes ", "", "Kubernetes", "Ana"]
    d.actions = [{ name: " ask ", model: " m " }]
    d.translation = { model: " m " }
    d.reviewer = { enabled: true, model: " m " }
    d.contexts = [{ name: " notes ", kinds: [] }]
    const next = Draft.normalised(d)
    compare([next.participants[0].name, next.kinds, next.stt.languages, next.stt.vocabulary, next.actions[0].name, next.actions[0].model,
      next.models[0].name, next.models[0].model, next.llm.model, next.stt.model, next.translation.model,
      next.reviewer.model, next.contexts[0].name, next.models[0].kinds, next.models[0].translates],
      ["Ana", ["meeting"], ["en"], ["Kubernetes", "Kubernetes", "Ana"], "ask", "m", "m", "id", "m", "w", "m", "m", "notes", ["meeting"], undefined])
    compare(d.models[0].name, " m ")
  }

  // A glossary saves trimmed; it is refused while a term is empty or two are
  // the same without case.
  function test_vocabulary_terms_are_saved_trimmed_and_must_differ() {
    const d = draft([], "", "")
    d.stt.vocabulary = [" Kubernetes", "Ana"]
    compare(paths(d), [])
    d.stt.vocabulary = ["", "Ana"]
    compare(paths(d), ["stt.vocabulary"])
    d.stt.vocabulary = ["ana", "Ana"]
    compare(paths(d), ["stt.vocabulary"])
  }

  // A replacement list saves trimmed with both flags filled, blank rows gone;
  // it is refused while a rule misses a side or two would match the same text
  // the same way.
  function test_replacements_are_saved_trimmed_and_must_be_complete_and_unique() {
    const d = draft([], "", "")
    d.stt.replacements = [{ from: " Kubernets ", to: " Kubernetes " }, { from: " ", to: "" }]
    compare(paths(d), [])
    compare(Draft.normalised(d).stt.replacements, [{ from: "Kubernets", to: "Kubernetes", case_sensitive: false, whole_word: true }])
    d.stt.replacements = [{ from: "Kubernets", to: "" }]
    compare(paths(d), ["stt.replacements.0"])
    d.stt.replacements = [{ from: "Eco", to: "a" }, { from: "eco", to: "b" }]
    compare(paths(d), ["stt.replacements"])
    // Matching case exactly is another way to match, so it may repeat.
    d.stt.replacements = [{ from: "Eco", to: "a" }, { from: "Eco", to: "b", case_sensitive: true }]
    compare(paths(d), [])
    d.stt.replacements = [{ from: "a", to: "b", whole_word: false }]
    compare(Draft.normalised(d).stt.replacements, [{ from: "a", to: "b", case_sensitive: false, whole_word: false }])
  }

  // An item's edit is made again on a saved config another save changed, only
  // while the lists the item lives in, and every list its edit reached, are
  // untouched there.
  function test_an_edit_is_made_again_on_a_newer_config_unless_its_list_changed() {
    const base = draft(JSON.parse(JSON.stringify(registered)), "w", "m")
    const rename = d => Draft.rename(d, 1, "fast", "m")
    const edited = JSON.parse(JSON.stringify(base))
    rename(edited)
    const elsewhere = JSON.parse(JSON.stringify(base))
    elsewhere.kinds = ["meeting", "idea"]
    const again = Draft.rebased(elsewhere, base, edited, ["models.1"], null, [rename])
    compare([again.models[1].name, again.llm.model, again.kinds], ["fast", "fast", ["meeting", "idea"]])
    const added = JSON.parse(JSON.stringify(base))
    added.models.unshift({ name: "x", type: "chat", provider: "llm", model: "x" })
    compare(Draft.rebased(added, base, edited, ["models.1"], null, [rename]), null)
  }

  // A kind's edit that picks its models reaches the models list: a save there
  // elsewhere puts it in conflict, while a save of a list it never reached does not.
  function test_an_edit_is_not_made_again_when_a_list_it_reached_changed() {
    const base = draft(JSON.parse(JSON.stringify(registered)), "w", "m")
    const serve = d => Draft.serve(d, "chat", "meeting", "m")
    const edited = JSON.parse(JSON.stringify(base))
    serve(edited)
    const models = JSON.parse(JSON.stringify(base))
    models.models.push({ name: "x", type: "chat", provider: "llm", model: "x" })
    compare(Draft.rebased(models, base, edited, ["kinds.0"], null, [serve]), null)
    const people = JSON.parse(JSON.stringify(base))
    people.participants = [{ name: "Ana", devices: [] }]
    const again = Draft.rebased(people, base, edited, ["kinds.0"], null, [serve])
    compare([again.models[1].kinds, again.participants.length], [["meeting"], 1])
  }

  // Cleanup is off until told otherwise; while on, its empty model follows the
  // chat default, which is then a default for cleanup too.
  function test_cleanup_defaults_off_and_follows_the_chat_default() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "", "")
    d.stt.cleanup = { mode: "llm", model: "", timeout_ms: 1500 }
    const picked = { transcription: "w", chat: "m", translation: "m", review: "m", cleanup: "m",
      automatic: ["transcription", "translation", "review", "cleanup"] }
    const shown = Draft.resolved(d, picked)
    compare(shown.automatic, ["transcription", "translation", "review", "cleanup"])
    compare(shown.draft.stt.cleanup.model, "m")
    compare(Draft.defaults(shown.draft, "m").map(entry => entry.use), ["translation", "review", "cleanup"])
    verify(Draft.users(shown.draft, "m").some(entry => entry.role === "cleanup"))
    compare([d.stt.cleanup.model, d.stt.cleanup.mode], ["", "llm"])
    Draft.makeDefault(d, "cleanup", "m")
    compare(d.stt.cleanup, { mode: "llm", model: "m", timeout_ms: 1500 })
    // A model renamed or removed follows in the cleanup model.
    d.models[1].name = "m"
    compare(Draft.rename(d, 1, "fast", "m"), "fast")
    compare(d.stt.cleanup.model, "fast")
    Draft.removeModel(d, 1)
    compare(d.stt.cleanup.model, "")
  }

  // Local cleanup runs on this device with no chat model: it follows no chat
  // default and names none.
  function test_local_cleanup_needs_no_chat_model() {
    const d = draft(JSON.parse(JSON.stringify(registered)), "", "")
    d.stt.cleanup = { mode: "local", model: "", timeout_ms: 1500 }
    // The daemon names no cleanup model while cleanup is local.
    const picked = { transcription: "w", chat: "m", translation: "m", review: "m", cleanup: "",
      automatic: ["transcription", "translation", "review"] }
    const shown = Draft.resolved(d, picked)
    compare(shown.automatic, ["transcription", "translation", "review"])
    compare(shown.draft.stt.cleanup.model, "")
    compare(Draft.defaults(shown.draft, "m").map(entry => entry.use), ["translation", "review"])
    verify(!Draft.users(shown.draft, "m").some(entry => entry.role === "cleanup"))
  }

  // Cleanup names a registered chat model when it names one, and its timeout
  // stays within what the daemon takes.
  function test_cleanup_names_a_registered_chat_model_and_a_sane_timeout() {
    const d = draft(registered, "", "")
    d.stt.cleanup = { mode: "llm", model: "gone", timeout_ms: 1500 }
    compare(paths(d), ["stt.cleanup.model"])
    d.stt.cleanup = { mode: "llm", model: "m", timeout_ms: 50 }
    compare(paths(d), ["stt.cleanup.timeout_ms"])
    d.stt.cleanup = { mode: "llm", model: "m", timeout_ms: 30001 }
    compare(paths(d), ["stt.cleanup.timeout_ms"])
    d.stt.cleanup = { mode: "off", model: "m", timeout_ms: 1500 }
    compare(paths(d), [])
    // Local names no chat model, so one that is gone is no problem; its
    // timeout still is.
    d.stt.cleanup = { mode: "local", model: "gone", timeout_ms: 1500 }
    compare(paths(d), [])
    d.stt.cleanup = { mode: "local", model: "", timeout_ms: 50 }
    compare(paths(d), ["stt.cleanup.timeout_ms"])
  }

  // A cleanup saves trimmed, with a known mode and a timeout in bounds.
  function test_cleanup_is_saved_trimmed_and_within_bounds() {
    const d = draft([], "", "")
    d.stt.cleanup = { mode: "llm", model: " m ", timeout_ms: 50000 }
    compare(Draft.normalised(d).stt.cleanup, { mode: "llm", model: "m", timeout_ms: 30000 })
    d.stt.cleanup = { mode: "local", model: "", timeout_ms: 1500 }
    compare(Draft.normalised(d).stt.cleanup, { mode: "local", model: "", timeout_ms: 1500 })
    d.stt.cleanup = { mode: "other", model: "", timeout_ms: 5 }
    compare(Draft.normalised(d).stt.cleanup, { mode: "off", model: "", timeout_ms: 100 })
    delete d.stt.cleanup
    compare(Draft.normalised(d).stt.cleanup, undefined)
  }
}
