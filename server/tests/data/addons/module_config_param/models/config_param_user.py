from odoo import api, fields, models


class IrConfigParameter(models.Model):
    _inherit = 'ir.config_parameter'

    @api.model
    def get_bool(self, key, default=False):
        return bool(self.get_param(key, default))

    @api.model
    def set_bool(self, key, value):
        return self.set_param(key, str(value))

    @api.model
    def get_int(self, key, default=0):
        return int(self.get_param(key, default))

    @api.model
    def get_str(self, key, default=''):
        return str(self.get_param(key, default))


class ConfigParamOther(models.Model):
    _name = 'config.param.other'
    _description = 'Not the config parameter model'

    def get_param(self, key, default=None):
        return default


class ConfigParamUser(models.Model):
    _name = 'config.param.user'
    _description = 'Config parameter users'

    def use_params(self, dynamic_key):
        icp = self.env['ir.config_parameter'].sudo()
        alpha = icp.get_param('cp.alpha')
        icp.set_param('cp.beta', 'value')
        beta = icp.get_param('cp.beta')
        flag = icp.get_bool('cp.flag')
        icp.set_bool('cp.flag2', True)
        number = icp.get_int('cp.number')
        text = icp.get_str('cp.text')
        unknown = icp.get_param('cp.unknown')
        dynamic = icp.get_param(dynamic_key)
        formatted = icp.get_param(f'cp.{dynamic_key}')
        partial = icp.get_param('cp.')
        other = self.env['config.param.other'].get_param('cp.')
        return alpha, beta, flag, number, text, unknown, dynamic, formatted, partial, other


class ResConfigSettings(models.TransientModel):
    _inherit = 'res.config.settings'

    cp_gamma = fields.Char(config_parameter='cp.gamma')
    cp_alpha_copy = fields.Char(config_parameter='cp.alpha')

    def read_gamma(self):
        return self.env['ir.config_parameter'].sudo().get_param('cp.gamma')
