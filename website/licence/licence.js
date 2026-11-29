/* Licence page: the request form. The theme switch is shared, in /theme-switch.js. */
(() => {
  function setupForm() {
    const form = document.getElementById("licence-form");
    if (!form) return;
    // Native validation stays on until this handler is attached, so a no-JS
    // visitor gets the browser's own guidance instead of an unstyled JSON page.
    form.noValidate = true;
    const status = document.getElementById("licence-status");
    const success = document.getElementById("licence-success");
    const submit = document.getElementById("licence-submit");
    const fields = {
      name: { input: document.getElementById("licence-name"), error: document.getElementById("licence-name-error") },
      email: { input: document.getElementById("licence-email"), error: document.getElementById("licence-email-error") },
      use: { input: document.getElementById("licence-use"), error: document.getElementById("licence-use-error") },
    };
    const emailShape = /^[^@\s]+@[^@\s]+\.[^@\s]+$/;
    let sending = false;

    function setStatus(text) {
      if (!status) return;
      status.textContent = text || "";
    }

    function setError(key, text) {
      const field = fields[key];
      if (!field?.input) return;
      field.input.setAttribute("aria-invalid", "true");
      if (field.error) {
        field.error.textContent = text;
        field.error.hidden = false;
      }
    }

    function clearError(key) {
      const field = fields[key];
      if (!field?.input) return;
      field.input.removeAttribute("aria-invalid");
      if (field.error) {
        field.error.textContent = "";
        field.error.hidden = true;
      }
    }

    function validate() {
      let firstInvalid = null;
      const values = {
        name: fields.name.input?.value.trim() || "",
        email: fields.email.input?.value.trim() || "",
        use: fields.use.input?.value.trim() || "",
      };
      Object.keys(fields).forEach((key) => clearError(key));
      if (!values.name) {
        setError("name", "Please add your name.");
        firstInvalid ||= fields.name.input;
      }
      if (!values.email) {
        setError("email", "Please add your email address.");
        firstInvalid ||= fields.email.input;
      } else if (!emailShape.test(values.email)) {
        setError("email", "Please check the email address.");
        firstInvalid ||= fields.email.input;
      }
      if (!values.use) {
        setError("use", "Please tell us how you plan to use MiRef.");
        firstInvalid ||= fields.use.input;
      }
      return firstInvalid;
    }

    form.addEventListener("submit", async (event) => {
      event.preventDefault();
      if (sending) return;
      setStatus("");
      const invalid = validate();
      if (invalid) {
        invalid.focus();
        setStatus("Please check the highlighted fields.");
        return;
      }

      const payload = {};
      new FormData(form).forEach((value, key) => {
        payload[key] = value;
      });

      sending = true;
      if (submit) {
        submit.disabled = true;
        submit.textContent = "Sending…";
      }

      try {
        const response = await fetch(form.action, {
          method: "POST",
          headers: { "Content-Type": "application/json", Accept: "application/json" },
          body: JSON.stringify(payload),
        });
        let result = null;
        try {
          result = await response.json();
        } catch {
          result = null;
        }
        if (response.ok && result && result.ok) {
          form.hidden = true;
          if (success) {
            success.hidden = false;
            success.focus();
          }
          return;
        }
        setStatus((result && result.error) || "We couldn't send your request. Please try again.");
        status?.focus();
      } catch {
        setStatus("We couldn't reach the server. Check your connection and try again.");
        status?.focus();
      } finally {
        sending = false;
        if (submit) {
          submit.disabled = false;
          submit.textContent = "Send request";
        }
      }
    });

    Object.keys(fields).forEach((key) => {
      const input = fields[key].input;
      if (!input) return;
      input.addEventListener("input", () => clearError(key));
    });
  }

  setupForm();
})();
