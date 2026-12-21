import { ScanLineIcon } from 'lucide-react';
import { useRef, useState } from 'react';

import { FieldShell, SelectField, TextField } from '@/components/field';
import { Button } from '@/components/ui/button';
import { Textarea } from '@/components/ui/textarea';
import { useNotify } from '@/components/ui/toaster';

import { useCardCaptureMode } from '../capture/context';
import { countries } from '../domain/countries';
import {
  cardNumberError,
  expiryError,
  hasErrors,
  hintError,
  parseExpiry,
  requiredError,
  securityCodeError,
  splitWebsites,
  variableNameError,
} from '../forms';
import { useAddContact, useAddEnvironmentSecret, useAddLogin, useAddPaymentCard } from '../queries';
import { FormDialog } from './form-dialog';
import { HostedCardField, type HostedCardController } from './hosted-card-field';
import { SecretField } from './secret-field';

interface DialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
}

function HintField({
  id,
  value,
  onChange,
  error,
}: {
  id: string;
  value: string;
  onChange: (v: string) => void;
  error?: string | undefined;
}) {
  return (
    <FieldShell
      id={id}
      label="Usage hint (optional)"
      hint="Tells an agent when this item is the right one. Never put a secret here."
      error={error}
    >
      <Textarea id={id} value={value} onChange={(event) => onChange(event.target.value)} rows={2} />
    </FieldShell>
  );
}

export function AddLoginDialog({ open, onOpenChange }: DialogProps) {
  const add = useAddLogin();
  const notify = useNotify();
  const [website, setWebsite] = useState('');
  const [more, setMore] = useState('');
  const [username, setUsername] = useState('');
  const [password, setPassword] = useState('');
  const [hint, setHint] = useState('');
  const [attempted, setAttempted] = useState(false);

  const errors = {
    website: requiredError(website, 'A login needs at least one website.'),
    username: requiredError(username, 'A username or email is required.'),
    password: requiredError(password, 'A password is required.'),
    hint: hintError(hint),
  };

  const reset = () => {
    add.reset();
    setAttempted(false);
    setWebsite('');
    setMore('');
    setUsername('');
    setPassword('');
    setHint('');
  };
  const change = (next: boolean) => {
    if (!next) reset();
    onOpenChange(next);
  };
  const submit = async () => {
    setAttempted(true);
    if (hasErrors(errors)) return;
    const input = { websites: splitWebsites(website, more), username, password, usageHint: hint };
    // The password leaves component state as soon as it is handed to the client.
    setPassword('');
    try {
      await add.mutateAsync(input);
      notify.success('Login added', website.trim());
      change(false);
    } catch {
      return;
    }
  };
  const shown = <K extends keyof typeof errors>(key: K) => (attempted ? errors[key] : undefined);

  return (
    <FormDialog
      open={open}
      onOpenChange={change}
      title="Add login"
      description="Agents can sign in with this login after you grant it. The password is write-only and is never shown again."
      submitLabel="Add login"
      pendingLabel="Adding..."
      pending={add.isPending}
      error={add.error}
      errorTitle="The login was rejected"
      onSubmit={() => void submit()}
    >
      <TextField
        id="login-website"
        label="Website"
        value={website}
        onChange={setWebsite}
        error={shown('website')}
        placeholder="github.com"
      />
      <FieldShell id="login-more" label="Additional websites (optional)" hint="One per line, or comma separated.">
        <Textarea id="login-more" value={more} onChange={(event) => setMore(event.target.value)} rows={2} />
      </FieldShell>
      <TextField
        id="login-username"
        label="Username or email"
        value={username}
        onChange={setUsername}
        error={shown('username')}
        autoComplete="off"
      />
      <SecretField
        id="login-password"
        label="Password"
        value={password}
        onChange={setPassword}
        error={shown('password')}
      />
      <HintField id="login-hint" value={hint} onChange={setHint} error={shown('hint')} />
    </FormDialog>
  );
}

export function AddCardDialog({ open, onOpenChange }: DialogProps) {
  const add = useAddPaymentCard();
  const notify = useNotify();
  const [number, setNumber] = useState('');
  const [expiry, setExpiry] = useState('');
  const [code, setCode] = useState('');
  const [name, setName] = useState('');
  const [nickname, setNickname] = useState('');
  const [billing, setBilling] = useState('');
  const [hint, setHint] = useState('');
  const [attempted, setAttempted] = useState(false);
  const mode = useCardCaptureMode();
  const hosted = mode.kind === 'hosted';
  const controller = useRef<HostedCardController | undefined>(undefined);
  const [captureError, setCaptureError] = useState<unknown>();

  const errors = {
    number: hosted ? undefined : cardNumberError(number),
    expiry: hosted ? undefined : expiryError(expiry),
    code: hosted ? undefined : securityCodeError(code),
    name: requiredError(name, 'The name on the card is required.'),
    hint: hintError(hint),
  };

  const reset = () => {
    add.reset();
    setAttempted(false);
    setCaptureError(undefined);
    setNumber('');
    setExpiry('');
    setCode('');
    setName('');
    setNickname('');
    setBilling('');
    setHint('');
  };
  const change = (next: boolean) => {
    if (!next) reset();
    onOpenChange(next);
  };
  const submit = async () => {
    setAttempted(true);
    setCaptureError(undefined);
    if (mode.kind === 'unconfigured') return;
    if (hosted) {
      if (hasErrors(errors)) return;
      let handle;
      try {
        // The card is confirmed inside the provider's frame; only the handle comes back.
        handle = await (controller.current?.confirm(name) ??
          Promise.reject(new Error('The card form is still loading.')));
      } catch (error) {
        setCaptureError(error);
        return;
      }
      try {
        await add.mutateAsync({
          capture: handle,
          cardholderName: name,
          nickname,
          billingAddress: billing,
          usageHint: hint,
        });
        notify.success('Card added', nickname.trim() || name.trim());
        change(false);
      } catch {
        return;
      }
      return;
    }
    const parsed = parseExpiry(expiry);
    if (hasErrors(errors) || !parsed) return;
    const capture = { number, expiryMonth: parsed.month, expiryYear: parsed.year, securityCode: code };
    // The number and security code leave component state as soon as they are handed over.
    setNumber('');
    setCode('');
    try {
      await add.mutateAsync({
        capture,
        cardholderName: name,
        nickname,
        billingAddress: billing,
        usageHint: hint,
      });
      notify.success('Card added', nickname.trim() || name.trim());
      change(false);
    } catch {
      return;
    }
  };
  const shown = <K extends keyof typeof errors>(key: K) => (attempted ? errors[key] : undefined);

  return (
    <FormDialog
      open={open}
      onOpenChange={change}
      title="Add card"
      description="The card is captured, tokenized and verified by the payment processor. Only the last four digits and the expiry are kept visible."
      submitLabel="Add card"
      pendingLabel="Verifying..."
      pending={add.isPending}
      error={add.error ?? captureError}
      errorTitle="The card was rejected"
      submitDisabled={mode.kind === 'unconfigured'}
      onSubmit={() => void submit()}
    >
      <Button type="button" variant="outline" disabled title="Camera capture is not available yet">
        <ScanLineIcon data-icon="inline-start" />
        Scan card
      </Button>
      {mode.kind === 'unconfigured' ? (
        <p role="alert" className="text-muted-foreground text-sm">
          Card capture is not configured. Set VITE_TROGONAI_AGENT_VAULT_CARD_PUBLISHABLE_KEY to add a card.
        </p>
      ) : null}
      {mode.kind === 'hosted' ? (
        <HostedCardField
          id="card-hosted"
          label="Card"
          capture={mode.capture}
          onController={(next) => {
            controller.current = next;
          }}
        />
      ) : null}
      {mode.kind === 'fake' ? (
        <>
          <SecretField
            id="card-number"
            label="Card number"
            value={number}
            onChange={setNumber}
            error={shown('number')}
            inputMode="numeric"
          />
          <div className="grid grid-cols-2 gap-3">
            <TextField
              id="card-expiry"
              label="Expiry"
              value={expiry}
              onChange={setExpiry}
              error={shown('expiry')}
              placeholder="MM/YY"
            />
            <SecretField
              id="card-code"
              label="Security code"
              value={code}
              onChange={setCode}
              error={shown('code')}
              inputMode="numeric"
            />
          </div>
        </>
      ) : null}
      <TextField
        id="card-name"
        label="Name on card"
        value={name}
        onChange={setName}
        error={shown('name')}
        autoComplete="off"
      />
      <TextField
        id="card-nickname"
        label="Nickname (optional)"
        value={nickname}
        onChange={setNickname}
        placeholder="Travel card"
      />
      <FieldShell id="card-billing" label="Billing address (optional)">
        <Textarea id="card-billing" value={billing} onChange={(event) => setBilling(event.target.value)} rows={2} />
      </FieldShell>
      <HintField id="card-hint" value={hint} onChange={setHint} error={shown('hint')} />
    </FormDialog>
  );
}

export function AddContactDialog({ open, onOpenChange }: DialogProps) {
  const add = useAddContact();
  const notify = useNotify();
  const [name, setName] = useState('');
  const [email, setEmail] = useState('');
  const [phone, setPhone] = useState('');
  const [lines, setLines] = useState(['', '']);
  const [locality, setLocality] = useState('');
  const [region, setRegion] = useState('');
  const [postalCode, setPostalCode] = useState('');
  const [countryCode, setCountryCode] = useState('');
  const [hint, setHint] = useState('');
  const [attempted, setAttempted] = useState(false);

  const errors = { name: requiredError(name, 'A name is required.'), hint: hintError(hint) };

  const reset = () => {
    add.reset();
    setAttempted(false);
    setName('');
    setEmail('');
    setPhone('');
    setLines(['', '']);
    setLocality('');
    setRegion('');
    setPostalCode('');
    setCountryCode('');
    setHint('');
  };
  const change = (next: boolean) => {
    if (!next) reset();
    onOpenChange(next);
  };
  const submit = async () => {
    setAttempted(true);
    if (hasErrors(errors)) return;
    try {
      await add.mutateAsync({
        name,
        email,
        phone,
        address: { lines, locality, region, postalCode, countryCode },
        usageHint: hint,
      });
      notify.success('Contact info added', name.trim());
      change(false);
    } catch {
      return;
    }
  };
  const shown = <K extends keyof typeof errors>(key: K) => (attempted ? errors[key] : undefined);

  return (
    <FormDialog
      open={open}
      onOpenChange={change}
      title="Add contact info"
      description="Contact info is active right away. Agents can fill forms with it after you grant it."
      submitLabel="Add contact info"
      pendingLabel="Adding..."
      pending={add.isPending}
      error={add.error}
      errorTitle="The contact info was rejected"
      onSubmit={() => void submit()}
    >
      <TextField id="contact-name" label="Name" value={name} onChange={setName} error={shown('name')} />
      <TextField id="contact-email" label="Email" value={email} onChange={setEmail} />
      <TextField id="contact-phone" label="Phone" value={phone} onChange={setPhone} />
      <TextField
        id="contact-address-1"
        label="Address line 1"
        value={lines[0] ?? ''}
        onChange={(value) => setLines([value, lines[1] ?? ''])}
        autoComplete="off"
      />
      <TextField
        id="contact-address-2"
        label="Address line 2"
        value={lines[1] ?? ''}
        onChange={(value) => setLines([lines[0] ?? '', value])}
        autoComplete="off"
      />
      <TextField id="contact-locality" label="City" value={locality} onChange={setLocality} />
      <TextField id="contact-region" label="State or region" value={region} onChange={setRegion} />
      <TextField id="contact-postal-code" label="Postal code" value={postalCode} onChange={setPostalCode} />
      <SelectField
        id="contact-country"
        label="Country"
        value={countryCode}
        options={[{ value: '', label: 'No country' }, ...countries.map((c) => ({ value: c.code, label: c.name }))]}
        onChange={setCountryCode}
      />
      <HintField id="contact-hint" value={hint} onChange={setHint} error={shown('hint')} />
    </FormDialog>
  );
}

export function AddEnvironmentSecretDialog({ open, onOpenChange }: DialogProps) {
  const add = useAddEnvironmentSecret();
  const notify = useNotify();
  const [variable, setVariable] = useState('');
  const [label, setLabel] = useState('');
  const [value, setValue] = useState('');
  const [hint, setHint] = useState('');
  const [attempted, setAttempted] = useState(false);

  const errors = {
    variable: variableNameError(variable),
    value: requiredError(value, 'A secret value is required.'),
    hint: hintError(hint),
  };

  const reset = () => {
    add.reset();
    setAttempted(false);
    setVariable('');
    setLabel('');
    setValue('');
    setHint('');
  };
  const change = (next: boolean) => {
    if (!next) reset();
    onOpenChange(next);
  };
  const submit = async () => {
    setAttempted(true);
    if (hasErrors(errors)) return;
    const input = { variableName: variable.trim(), label, secretValue: value, usageHint: hint };
    // The secret value leaves component state as soon as it is handed to the client.
    setValue('');
    try {
      await add.mutateAsync(input);
      notify.success('Environment secret added', variable.trim());
      change(false);
    } catch {
      return;
    }
  };
  const shown = <K extends keyof typeof errors>(key: K) => (attempted ? errors[key] : undefined);

  return (
    <FormDialog
      open={open}
      onOpenChange={change}
      title="Add environment secret"
      description="Agents can bind this as an environment variable in a sandbox after you grant it. The value is write-only."
      submitLabel="Add secret"
      pendingLabel="Adding..."
      pending={add.isPending}
      error={add.error}
      errorTitle="The secret was rejected"
      onSubmit={() => void submit()}
    >
      <TextField
        id="env-variable"
        label="Variable name"
        value={variable}
        onChange={setVariable}
        error={shown('variable')}
        mono
        placeholder="OPENAI_API_KEY"
      />
      <TextField id="env-label" label="Label (optional)" value={label} onChange={setLabel} placeholder="OpenAI key" />
      <SecretField id="env-value" label="Secret value" value={value} onChange={setValue} error={shown('value')} />
      <HintField id="env-hint" value={hint} onChange={setHint} error={shown('hint')} />
    </FormDialog>
  );
}
