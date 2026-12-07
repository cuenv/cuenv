package main

import (
	"context"
	"path/filepath"
	"time"

	"github.com/hashicorp/terraform-plugin-framework/ephemeral"
	"github.com/hashicorp/terraform-plugin-framework/ephemeral/schema"
	"github.com/hashicorp/terraform-plugin-framework/path"
	"github.com/hashicorp/terraform-plugin-framework/types"
)

// ephemeralKey is an ephemeral resource: a value that exists only while a run
// needs it. Open journals the open and returns a synthetic secret in `value`; the
// result is deterministic per name so tests can compare it with what a
// consumer received (see journalDigest). Flag files change behaviour:
//
//	ephemeral-fail-open       Open fails, echoing the name
//	ephemeral-unknown-result  Open returns an unknown value
//	ephemeral-renew           Open asks to be renewed after one second; Renew
//	                          journals and asks again
//	ephemeral-fail-close      Close fails
type ephemeralKey struct{}

type ephemeralKeyModel struct {
	Name  types.String `tfsdk:"name"`
	Value types.String `tfsdk:"value"`
}

func (*ephemeralKey) Metadata(_ context.Context, _ ephemeral.MetadataRequest, response *ephemeral.MetadataResponse) {
	response.TypeName = "fake_ephemeral_key"
}

func (*ephemeralKey) Schema(_ context.Context, _ ephemeral.SchemaRequest, response *ephemeral.SchemaResponse) {
	response.Schema = schema.Schema{Attributes: map[string]schema.Attribute{
		"name":  schema.StringAttribute{Required: true},
		"value": schema.StringAttribute{Computed: true, Sensitive: true},
	}}
}

func (*ephemeralKey) ValidateConfig(ctx context.Context, request ephemeral.ValidateConfigRequest, response *ephemeral.ValidateConfigResponse) {
	var name types.String
	response.Diagnostics.Append(request.Config.GetAttribute(ctx, path.Root("name"), &name)...)
	journal("ephemeral: Validate known=%t", !name.IsNull() && !name.IsUnknown())
}

func (*ephemeralKey) Open(ctx context.Context, request ephemeral.OpenRequest, response *ephemeral.OpenResponse) {
	var model ephemeralKeyModel
	response.Diagnostics.Append(request.Config.Get(ctx, &model)...)
	if response.Diagnostics.HasError() {
		return
	}
	journal("ephemeral: Open name=%s", model.Name.ValueString())
	if flag("ephemeral-fail-open") {
		response.Diagnostics.AddError("ephemeral open rejected "+model.Name.ValueString(), "echo "+model.Name.ValueString())
		return
	}
	model.Value = types.StringValue("ephemeral-secret-" + filepath.Base(currentDirectory()) + "-" + model.Name.ValueString())
	if flag("ephemeral-unknown-result") {
		model.Value = types.StringUnknown()
	}
	response.Diagnostics.Append(response.Result.Set(ctx, &model)...)
	response.Private.SetKey(ctx, "lease", []byte(`"lease-`+model.Name.ValueString()+`"`))
	if flag("ephemeral-renew") {
		response.RenewAt = time.Now().Add(time.Second)
	}
}

func (*ephemeralKey) Renew(ctx context.Context, request ephemeral.RenewRequest, response *ephemeral.RenewResponse) {
	lease, _ := request.Private.GetKey(ctx, "lease")
	journal("ephemeral: Renew lease=%s", string(lease))
	response.RenewAt = time.Now().Add(time.Second)
}

func (*ephemeralKey) Close(ctx context.Context, request ephemeral.CloseRequest, response *ephemeral.CloseResponse) {
	lease, _ := request.Private.GetKey(ctx, "lease")
	journal("ephemeral: Close lease=%s", string(lease))
	if flag("ephemeral-fail-close") {
		response.Diagnostics.AddError("ephemeral close rejected", "close failed")
	}
}
