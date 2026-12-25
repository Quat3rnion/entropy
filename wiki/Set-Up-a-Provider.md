# Set Up a Provider

Add an inference provider before you assign a card that needs a model. Provider credentials stay on the controller host or in the encrypted secret store.

1. Open Control Center and select Providers. Choose Add provider. Expected result: the provider form opens.
2. Select the provider type and protocol. Enter its endpoint and model. Expected result: the form has the connection details for one hosted or local provider.
3. Choose an authentication source. Choose `none` when the endpoint needs no credential. Choose a host environment variable or file for a host-managed credential. Use an inline secret only when needed. Expected result: the provider record does not expose a plaintext credential.
4. Save the provider and run Test. The test sends an authenticated request to discover models. Expected result: a successful test lists the models reported by the provider; a failed test shows an error.
5. Open Control Center and select Agents. Choose the provider and model for the required route. Expected result: the route has an enabled provider with a usable credential.

## Add a provider with sign-in

1. Sign in to Entropy as an Operator, Admin, or Owner. Open **Control Center → Providers → Add provider** and select a preset that uses sign-in.
2. Select **Start sign-in** and complete the provider's steps. You do not need to enter or select a model.
3. Check the provider card. Entropy adds the provider after it obtains a model list. **Provider** means the list came from the provider API. **models.dev** means Entropy used its cached catalogue and did not verify access for your account. Neither source verifies chat inference.
4. To use a model in Chat, open the model picker below the message box. Select a provider and model, or select a saved route. The next message uses that choice without changing the default. Sign-in does not set a default model for a new provider. Signing in again keeps the existing default.

If no relevant model list is available from either source, Entropy does not add the provider.

## Set the thinking level

1. Open the provider and select **Reasoning effort**. Choose a model and a level: none, minimal, low, medium, high, xhigh, or max. Expected result: the provider record shows the level.
2. Save the provider. Expected result: chat, card runs, and subagents send the level with each request for that model. Without a saved level, Entropy sends no level and the provider uses its default.
3. Anthropic has no none or minimal level: Entropy sends low. Gemini cannot turn thinking off and has no max level: Entropy sends minimal for none and xhigh for max. Each provider and model accepts only some levels. If the provider refuses a level, the request fails and Entropy shows the reason of the provider. Choose a different level or remove the row.

Entropy sends the level as `reasoning.effort` (Codex sign-in), the Chat Completions effort field (OpenAI-compatible), `output_config.effort` (Anthropic), or `generationConfig.thinkingConfig.thinkingLevel` (Gemini).

## Set fallback models

Add fallback models to a saved route when more than one provider or model can do the work. Entropy retries temporary rate limits and connection failures that occur before the request was sent. It tries a fallback immediately for billing, usage, quota, or credential errors. Only models that meet project policy and have a free provider slot can receive the request. Entropy does not try a fallback after a provider policy refusal or when a connection failure leaves the request outcome unknown.

A direct model selection has no fallback. An autonomous implementation phase stays on its admitted model. If it reaches a usage or billing limit, read the provider and model in the card's block reason.

## Compare Codex usage with API pricing

Usage and Statistics can show an **API-equivalent estimate** for measured requests through the Codex subscription. This is what the tokens would cost at standard OpenAI API rates. It is not a charge and does not count toward spending limits.

Entropy uses the current saved provider configuration and requires an exact model in the OpenAI section of its cached models.dev catalogue. It includes cached input when it selects a prompt tier. For `gpt-6.2-sol`, the [long-prompt rate](https://developers.openai.com/api/docs/pricing) applies above 272,000 input tokens. Entropy skips requests without measured prompt tokens or a clear API price. A cost the provider reported stays separate. A previous provider configuration or price is not preserved in the estimate.

## Set a provider concurrency cap

1. Open Control Center. Select Providers. Find the provider. Expected result: its Concurrency controls are visible.
2. Enter a whole number from 0 to 10000 in `Maximum concurrent requests`. Select `Save cap`. Expected result: chat, scheduled prompts, and card runs share this limit for the provider.
3. Enter `0` to pause new requests to this provider. At the cap, chat can report `Model busy`; scheduled prompts or card phases can wait in the queue.
4. Leave the field empty. Select `Save cap` to remove the cap. You can also select `Clear cap`. Expected result: no concurrency limit remains.

When the controller requires sign-in, use an Admin or Owner account to save or clear a cap.

Do not paste credentials into a chat, card, or project file. If you use `ENTROPY_SECRET_KEY`, back it up privately. Changing or losing the key can make inline credentials unreadable.

Inference routing is separate from tool network access. A local-only or offline project can refuse hosted inference even when its provider is configured.

See [Providers and credentials](https://github.com/Quat3rnion/entropy/blob/main/docs/providers.md), [provider concurrency limits](https://github.com/Quat3rnion/entropy/blob/main/docs/providers.md#concurrency-limits), and [Agents, models, permissions and skills](https://github.com/Quat3rnion/entropy/blob/main/docs/agents-and-models.md).
